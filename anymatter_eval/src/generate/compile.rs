use super::spec::{
    pinned_subject_brief, AliasDirective, Anchor, ContextPack, EmailJob, ForbiddenAlias,
    ForbiddenReason, OtpDirective, ParticipantRole, SpecCard, META_TERMS,
};
use super::stable_hash;
use super::validate::is_annotation_clause;
use super::validate::reply_subject_prefix;
use crate::schema::{
    Alias, AliasKind, CalendarMethod, Email, EmailClass, Event, Evidence, Language, Organization,
    OtpFormat, Participant, Person, Thread, ValueTable, World,
};
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;

const NO_CONFUSION_ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const FR_REGISTER_GUIDANCE: &str = "Match the closing register to the body — 'Bien à vous'/'Cordialement' only with vous; with tu use 'Merci', 'À bientôt', 'Bise' as fits";

/// The deterministic OTP code for an email; the generator bakes it
/// into bodies and emission regenerates the identical value.
pub fn mint_otp(scenario_id: &str, email_id: &str, format: OtpFormat) -> String {
    let mut h = stable_hash(&[scenario_id, email_id]);
    match format {
        OtpFormat::Digits6 => format!("{:06}", h % 1_000_000),
        OtpFormat::Alnum8 => {
            let mut code = String::new();
            for _ in 0..8 {
                code.push(
                    NO_CONFUSION_ALPHABET[(h % NO_CONFUSION_ALPHABET.len() as u64) as usize]
                        as char,
                );
                h = h
                    .wrapping_mul(1099511628211)
                    .wrapping_add(0x9e3779b97f4a7c15);
            }
            code
        }
    }
}

struct WorldIndex<'a> {
    world: &'a World,
    people: HashMap<&'a str, &'a Person>,
    orgs: HashMap<&'a str, &'a Organization>,
    events: HashMap<&'a str, &'a Event>,
    threads: HashMap<&'a str, &'a Thread>,
    emails: HashMap<&'a str, &'a Email>,
    value_tables: Vec<&'a ValueTable>,
}

impl<'a> WorldIndex<'a> {
    fn new(world: &'a World) -> Self {
        WorldIndex {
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
            events: world
                .timeline
                .events
                .iter()
                .map(|e| (e.id.as_str(), e))
                .collect(),
            threads: world.threads.iter().map(|t| (t.id.as_str(), t)).collect(),
            emails: world.emails.iter().map(|e| (e.id.as_str(), e)).collect(),
            value_tables: world.value_tables.iter().collect(),
        }
    }

    fn event(&self, event_id: &str) -> Option<&'a Event> {
        self.events.get(event_id).copied()
    }

    fn entity_name(&self, entity_id: &str) -> Option<&'a str> {
        match (self.people.get(entity_id), self.orgs.get(entity_id)) {
            (Some(person), _) => Some(person.canonical.name.as_str()),
            (None, Some(org)) => Some(org.name.as_str()),
            (None, None) => None,
        }
    }
}

/// Expand a frozen world into one self-contained generation job per
/// email, in world order. Pure: the same world compiles to byte-identical
/// serializations.
pub fn compile(world: &World) -> Vec<EmailJob> {
    let index = WorldIndex::new(world);
    world
        .emails
        .iter()
        .map(|email| {
            let thread = index.threads.get(email.thread.as_str()).copied();
            let position = thread
                .and_then(|t| t.emails.iter().position(|id| id == &email.id))
                .unwrap_or(0);
            EmailJob {
                email: email.clone(),
                spec: compile_spec_card(world, &index, email, position, thread),
                context: compile_context_pack(&index, email, thread, position),
            }
        })
        .collect()
}

fn compile_spec_card(
    world: &World,
    index: &WorldIndex,
    email: &Email,
    position: usize,
    thread: Option<&Thread>,
) -> SpecCard {
    let aliases = alias_directives(world, email);
    let designated: HashSet<&str> = aliases
        .iter()
        .map(|d| d.entity_id.as_str())
        .chain(email.mentions.iter().map(String::as_str))
        .collect();
    let otp = email.otp.as_ref().map(|shape| OtpDirective {
        code: mint_otp(&world.meta.scenario_id, &email.id, shape.format),
        format: shape.format,
        placement: shape.placement,
    });
    let sanctioned: HashSet<String> = aliases
        .iter()
        .map(|d| d.display.clone())
        .chain(
            email
                .mentions
                .iter()
                .flat_map(|id| entity_surfaces(world, id, false)),
        )
        .chain(name_evidence_surfaces(world, email))
        .collect();
    let required = required_anchors(index, email, &otp, position);
    let own_dates: HashSet<NaiveDate> = anchor_dates(&required)
        .iter()
        .map(|(date, _)| *date)
        .collect();
    let guidance = body_guidance(index, email, &required);
    let forbidden_aliases =
        compile_forbidden_aliases(world, email, &aliases, &designated, &sanctioned);
    let pin = thread_subject_pin(thread, position, email);
    let brief = subject_brief(index, email, pin.as_deref(), &forbidden_aliases);
    SpecCard {
        email_id: email.id.clone(),
        thread_id: email.thread.clone(),
        position_in_thread: position,
        subject_pinned: pin,
        cold_shape: is_cold_mail(email),
        newsletter_issue: newsletter_issue(index, email),
        forbidden_aliases,
        required,
        forbidden: forbidden_anchors(world, index, email, position, &own_dates),
        otp,
        body_guidance: guidance,
        subject_brief: brief,
        meta_terms: META_TERMS.iter().map(|term| term.to_string()).collect(),
        aliases,
    }
}

/// One directive per participant (sender, to, cc, reply-to) carrying
/// the exact surface form this email pins for them; `distinctive`
/// marks the nickname/formal/initials forms the draft must name in its
/// salutation or sign-off.
pub(crate) fn alias_directives(world: &World, email: &Email) -> Vec<AliasDirective> {
    let sender = std::iter::once((ParticipantRole::Sender, &email.sender));
    let to = email.to.iter().map(|p| (ParticipantRole::To, p));
    let cc = email.cc.iter().map(|p| (ParticipantRole::Cc, p));
    let reply_to = email.reply_to.iter().map(|p| (ParticipantRole::ReplyTo, p));
    sender
        .chain(to)
        .chain(cc)
        .chain(reply_to)
        .map(|(role, participant)| AliasDirective {
            role,
            entity_id: participant
                .person
                .clone()
                .or_else(|| participant.organization.clone())
                .unwrap_or_default(),
            display: participant.alias.clone(),
            address: participant.address.clone(),
            distinctive: distinctive_pin(world, participant),
        })
        .collect()
}

/// The body must carry a pinned form only when it is a distinctive
/// alias kind that lives in prose: nicknames, formal titles, and
/// initials appear in salutations and signatures. Display names are
/// header material, and typo pins test header-level resolution — a
/// misspelled surname in a greeting is something no one writes.
fn distinctive_pin(world: &World, participant: &Participant) -> bool {
    let Some(person_id) = participant.person.as_deref() else {
        return false;
    };
    world
        .cast
        .people
        .iter()
        .find(|p| p.id == person_id)
        .map(|p| {
            p.aliases
                .iter()
                .find(|alias| alias.form == participant.alias)
                .map(|alias| {
                    matches!(
                        alias.kind,
                        AliasKind::Nickname | AliasKind::Formal | AliasKind::Initials
                    )
                })
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// The matter surfaces any member of a matter is sanctioned to write,
/// even when no participant carries them: a name-evidenced member MUST
/// name its matter (the evidence gate scans for it), and its
/// thread-neighbors naturally echo that phrase — so the cast-leakage
/// forbidden list never fights the matter's own naming. Empty for
/// emails outside every matter.
fn name_evidence_surfaces(world: &World, email: &Email) -> Vec<String> {
    world
        .matters
        .iter()
        .filter(|matter| {
            matter.threads.iter().any(|thread| thread == &email.thread)
                || matter.emails.iter().any(|link| link.email == email.id)
        })
        .flat_map(|matter| crate::expand::skeleton::vocabulary::matter_surfaces(&matter.name))
        .collect()
}

fn compile_forbidden_aliases(
    world: &World,
    email: &Email,
    aliases: &[AliasDirective],
    designated: &HashSet<&str>,
    sanctioned: &HashSet<String>,
) -> Vec<ForbiddenAlias> {
    let mut out: Vec<ForbiddenAlias> = Vec::new();
    let mut push = |surface: String, entity_id: &str, reason: ForbiddenReason| {
        if sanctioned.contains(&surface) || out.iter().any(|f| f.surface == surface) {
            return;
        }
        out.push(ForbiddenAlias {
            surface,
            entity_id: entity_id.to_string(),
            reason,
        });
    };

    for directive in aliases {
        for (surface, designated_here) in
            forms_with_designation(world, &directive.entity_id, &email.id)
        {
            if surface != directive.display && !designated_here {
                push(
                    surface,
                    &directive.entity_id,
                    ForbiddenReason::WrongFormForParticipant,
                );
            }
        }
    }

    for directive in aliases {
        let Some(person) = world
            .cast
            .people
            .iter()
            .find(|p| p.id == directive.entity_id)
        else {
            continue;
        };
        let Some(group) = &person.collision_group else {
            continue;
        };
        for twin in
            world.cast.people.iter().filter(|p| {
                p.collision_group.as_deref() == Some(group.as_str()) && p.id != person.id
            })
        {
            for surface in entity_surfaces(world, &twin.id, false) {
                push(surface, &twin.id, ForbiddenReason::CollisionTwin);
            }
        }
    }

    for person in world.cast.people.iter().filter(|p| p.trap) {
        if designated.contains(person.id.as_str()) {
            continue;
        }
        for surface in entity_surfaces(world, &person.id, false) {
            push(surface, &person.id, ForbiddenReason::TrapNotDesignated);
        }
    }

    for entity_id in world
        .cast
        .people
        .iter()
        .map(|p| p.id.as_str())
        .chain(world.cast.organizations.iter().map(|o| o.id.as_str()))
        .filter(|id| !designated.contains(id))
    {
        for surface in entity_surfaces(world, entity_id, false) {
            push(surface, entity_id, ForbiddenReason::CastLeakage);
        }
    }
    out
}

fn aliases_of<'a>(world: &'a World, entity_id: &str) -> &'a [Alias] {
    if let Some(person) = world.cast.people.iter().find(|p| p.id == entity_id) {
        return &person.aliases;
    }
    if let Some(org) = world.cast.organizations.iter().find(|o| o.id == entity_id) {
        return &org.aliases;
    }
    &[]
}

/// Every surface form the cast declares for an entity: its alias forms
/// plus the canonical/person or organization name, optionally the
/// addresses, deduplicated in declaration order. The single derivation
/// shared by the spec-card validators, corpus trap scans, and lookup
/// alias resolution, so all of them agree on what a surface is.
pub(crate) fn entity_surfaces(world: &World, entity_id: &str, with_addresses: bool) -> Vec<String> {
    let mut forms: Vec<String> = aliases_of(world, entity_id)
        .iter()
        .map(|alias| alias.form.clone())
        .collect();
    if let Some(name) = entity_canonical_name(world, entity_id) {
        if !forms.contains(&name) {
            forms.push(name);
        }
    }
    if with_addresses {
        for address in entity_addresses(world, entity_id) {
            if !forms.contains(address) {
                forms.push(address.to_owned());
            }
        }
    }
    forms
}

fn entity_addresses<'a>(world: &'a World, entity_id: &str) -> &'a [String] {
    if let Some(person) = world.cast.people.iter().find(|p| p.id == entity_id) {
        return &person.addresses;
    }
    if let Some(org) = world.cast.organizations.iter().find(|o| o.id == entity_id) {
        return &org.addresses;
    }
    &[]
}

fn forms_with_designation(world: &World, entity_id: &str, email_id: &str) -> Vec<(String, bool)> {
    aliases_of(world, entity_id)
        .iter()
        .map(|alias| {
            (
                alias.form.clone(),
                alias.emails.iter().any(|pinned| pinned == email_id),
            )
        })
        .collect()
}

fn entity_canonical_name(world: &World, entity_id: &str) -> Option<String> {
    if let Some(person) = world.cast.people.iter().find(|p| p.id == entity_id) {
        return Some(person.canonical.name.clone());
    }
    world
        .cast
        .organizations
        .iter()
        .find(|o| o.id == entity_id)
        .map(|org| org.name.clone())
}

fn required_anchors(
    index: &WorldIndex,
    email: &Email,
    otp: &Option<OtpDirective>,
    position: usize,
) -> Vec<Anchor> {
    let mut anchors = Vec::new();
    for value_ref in &email.value_refs {
        if let Some(exact) = applicable_value(
            &index.value_tables,
            &value_ref.thread,
            &value_ref.key,
            value_ref.position,
        ) {
            anchors.push(Anchor::Value {
                key: value_ref.key.clone(),
                thread: value_ref.thread.clone(),
                exact,
            });
        }
    }
    anchor_thread_opening_values(index, email, position, &mut anchors);
    for event_id in &email.event_refs {
        if let Some(event) = index.event(event_id) {
            anchors.push(Anchor::EventDate {
                event_id: event.id.clone(),
                date: event.date,
            });
        }
    }
    if let Some(directive) = otp {
        anchors.push(Anchor::OtpCode {
            code: directive.code.clone(),
        });
    }
    for attachment in &email.attachments {
        anchors.push(Anchor::AttachmentName {
            filename: attachment.filename.clone(),
        });
    }
    for entity_id in &email.mentions {
        if index.entity_name(entity_id).is_some() {
            anchors.push(Anchor::Mention {
                entity_id: entity_id.clone(),
                accepted_forms: entity_surfaces(index.world, entity_id, false),
            });
        }
    }
    anchors
}

/// A thread's opening email states every value table's position-0
/// entry even when its value_refs is empty: without the anchor the
/// model never learns the value in force from the start and invents
/// its own dates for it.
fn anchor_thread_opening_values(
    index: &WorldIndex,
    email: &Email,
    position: usize,
    anchors: &mut Vec<Anchor>,
) {
    if position != 0 {
        return;
    }
    for table in index
        .value_tables
        .iter()
        .filter(|table| table.thread == email.thread)
    {
        let already = anchors.iter().any(|anchor| {
            matches!(anchor, Anchor::Value { key, thread, .. }
                if *key == table.key && *thread == table.thread)
        });
        if already {
            continue;
        }
        if let Some(entry) = table.positions.iter().find(|p| p.position == 0) {
            anchors.push(Anchor::Value {
                key: table.key.clone(),
                thread: table.thread.clone(),
                exact: entry.value.canonical(),
            });
        }
    }
}

fn forbidden_anchors(
    world: &World,
    index: &WorldIndex,
    email: &Email,
    position: usize,
    own_dates: &HashSet<NaiveDate>,
) -> Vec<Anchor> {
    let mut anchors = Vec::new();
    for value_ref in &email.value_refs {
        if let Some(table) = index
            .value_tables
            .iter()
            .find(|t| t.thread == value_ref.thread && t.key == value_ref.key)
        {
            for entry in table.positions.iter().filter(|p| p.position > position) {
                anchors.push(Anchor::Value {
                    key: value_ref.key.clone(),
                    thread: value_ref.thread.clone(),
                    exact: entry.value.canonical(),
                });
            }
        }
    }
    let horizon = email.date.date_naive();
    // The own-date exemption is sound because timeline_lines horizon-filters
    // the prompt: the model never sees the colliding event, only the shared date.
    for event in world
        .timeline
        .events
        .iter()
        .filter(|event| event.date > horizon && !own_dates.contains(&event.date))
    {
        anchors.push(Anchor::EventDate {
            event_id: event.id.clone(),
            date: event.date,
        });
    }
    anchors
}

/// The table value in force at a position, in its canonical string
/// form: the last entry at or before it (a value applies from its
/// position until the next change).
fn applicable_value(
    tables: &[&ValueTable],
    thread: &str,
    key: &str,
    position: usize,
) -> Option<String> {
    tables
        .iter()
        .find(|t| t.thread == thread && t.key == key)?
        .positions
        .iter()
        .rfind(|p| p.position <= position)
        .map(|p| p.value.canonical())
}

fn body_guidance(index: &WorldIndex, email: &Email, required: &[Anchor]) -> Vec<String> {
    let mut lines = Vec::new();
    let notes = email
        .notes
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    match email.class {
        EmailClass::Newsletter => lines.push(
            "Newsletter shape: a sectioned editorial issue closing with a marketing footer and an unsubscribe line; the subject never contains the word 'newsletter'."
                .to_string(),
        ),
        EmailClass::Transactional => lines.push(
            "Transactional shape: confirm the concrete facts plainly and close with a short receipt footer."
                .to_string(),
        ),
        EmailClass::Notification => lines.push(
            "Notification shape: a brief machine notice with no greeting and no signoff.".to_string(),
        ),
        EmailClass::Calendar => lines.push(
            match email.method {
                Some(CalendarMethod::Cancel) => {
                    "Calendar cancellation: state that the event is cancelled in brief administrative wording."
                }
                _ => "Calendar invite: propose the event with its date, time and attendees in invitation wording.",
            }
            .to_string(),
        ),
        EmailClass::Personal | EmailClass::Automated => {}
    }
    if email.class == EmailClass::Newsletter {
        if let Some(issue) = newsletter_issue(index, email) {
            lines.push(format!(
                "This is issue #{issue} of {}'s bulletin; issue numbers increase over time.",
                publication_name(index, email)
            ));
        }
        lines.push(format!(
            "The unsubscribe/footer must reference this sender's own list address {}; never another company's list.",
            own_list_address(&email.sender.address)
        ));
    }
    if email.class.is_automated() {
        lines.push(
            "The signature field must be null: any footer, contact, or unsubscribe wording belongs inside the body text."
                .to_string(),
        );
    }
    if notes.contains("receipt") {
        lines.push(
            "Receipt body: name the transaction and its outcome in factual lines.".to_string(),
        );
    }
    if notes.contains("digest") {
        lines.push("Digest body: round up several items under short headings.".to_string());
    }
    if notes.contains("mention") {
        lines
            .push("Mention notice: say where and by whom the recipient was mentioned.".to_string());
    }
    if is_bounce_tone(email, &notes) {
        lines.push(
            "Bounce tone: a terse machine-generated delivery-status notice with a failure reason."
                .to_string(),
        );
        if let Some(reason) = bounce_failure_reason(&notes) {
            lines.push(format!(
                "This bounce failed because {reason}; state that failure in the notice wording \
                 without quoting any email addresses."
            ));
        }
    }
    if is_ooo_tone(&notes) {
        lines.push("Auto-reply tone: an out-of-office notice that no human will read.".to_string());
        lines.push(
            "State a return date within a few days to two weeks AFTER this email's send date; never a past date, never months out."
                .to_string(),
        );
    }
    if is_cold_mail(email) {
        lines.push(
            "Machine text only: no greeting line, no signoff, no recipient name at the start — cold delivery-status/OTP wording."
                .to_string(),
        );
    }
    if email.flags.spam {
        lines.push(
            "Phish shape: urgency and alarm pressing for immediate action; header tells stay out of the body."
                .to_string(),
        );
    }
    if email.flags.is_mailing_list {
        lines.push("Mailing-list post: write to the whole list, not to one person.".to_string());
    }
    if let Some(shape) = &email.otp {
        let placement = match shape.placement {
            crate::schema::OtpPlacement::Subject => "subject line",
            crate::schema::OtpPlacement::Body => "body",
        };
        let shape_word = match shape.format {
            OtpFormat::Digits6 => "6-digit",
            OtpFormat::Alnum8 => "8-character alphanumeric",
        };
        lines.push(format!(
            "OTP mail: the code appears in the {placement} as a bare {shape_word} code with no neighboring digits."
        ));
    }
    if let Some(line) = name_anchor_line(index, email) {
        lines.push(line);
    }
    for attachment in &email.attachments {
        let lead = if attachment.suspicious {
            "Name the archive attachment casually by filename, see attached"
        } else {
            "Reference the attachment by filename, see attached"
        };
        lines.push(format!("{lead} {}.", attachment.filename));
    }
    for (date, is_deadline) in anchor_dates(required) {
        lines.push(date_relation_line(
            date,
            is_deadline,
            email.date.date_naive(),
        ));
    }
    for anchor in required {
        if let Anchor::EventDate { event_id, date } = anchor {
            if (email.date.date_naive() - *date).num_days() > 60 {
                lines.push(format!(
                    "For {event_id}: reference it in passing; the month and day without the year reads more natural for an old event"
                ));
            }
        }
    }
    if email.language == Language::Fr {
        lines.push("Write the body in French.".to_string());
        lines.push(FR_REGISTER_GUIDANCE.to_string());
    }
    lines
}

/// A name-evidenced member's body must carry the matter's reference
/// form — the output-side evidence gate scans for it — so its prompt
/// carries an explicit naming directive, overriding any softer
/// avoid-the-name wording elsewhere in the email's context.
fn name_anchor_line(index: &WorldIndex, email: &Email) -> Option<String> {
    if email.evidence != Some(Evidence::Name) {
        return None;
    }
    let matter = index.world.matters.iter().find(|matter| {
        matter.threads.iter().any(|thread| thread == &email.thread)
            || matter.emails.iter().any(|link| link.email == email.id)
    })?;
    let surfaces = crate::expand::skeleton::vocabulary::matter_surfaces(&matter.name);
    let surface = surfaces.last()?;
    Some(format!(
        "Anchor the ongoing work in the body: refer to it by name naturally at least once, \
         e.g. 'about {surface}' — this naming is required even if other guidance avoids \
         naming the work."
    ))
}

/// Where an anchor date sits relative to the send date, so the model
/// picks the right tense instead of inviting for past events.
fn date_relation_line(date: NaiveDate, is_deadline: bool, email_date: NaiveDate) -> String {
    let delta = (date - email_date).num_days();
    let mut line = if delta == 0 {
        format!("{date} is TODAY relative to this email")
    } else if delta > 0 {
        format!("{date} is {delta} days AFTER this email — discuss it as upcoming/future")
    } else {
        format!(
            "{date} is {} days BEFORE this email — it already happened; use past tense",
            -delta
        )
    };
    if is_deadline && delta < 0 {
        line.push_str(
            "; treat it as passed/overdue or discuss its change; do not propose it as future",
        );
    }
    line
}

fn parse_iso_date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}

/// Dates this email's own required anchors pin, with the deadline flag
/// of value anchors that carry one. A required date can never also be
/// a leak of a post-horizon event that shares it.
fn anchor_dates(required: &[Anchor]) -> Vec<(NaiveDate, bool)> {
    let mut dated: Vec<(NaiveDate, bool)> = Vec::new();
    for anchor in required {
        match anchor {
            Anchor::EventDate { date, .. } => {
                if !dated.iter().any(|(d, _)| *d == *date) {
                    dated.push((*date, false));
                }
            }
            Anchor::Value { key, exact, .. } => {
                let deadline = key.to_lowercase().contains("deadline");
                if let Some(date) = parse_iso_date(exact) {
                    match dated.iter_mut().find(|(d, _)| *d == date) {
                        Some(entry) => entry.1 |= deadline,
                        None => dated.push((date, deadline)),
                    }
                }
            }
            _ => {}
        }
    }
    dated
}

/// Machine-toned mail: OTP codes, bounces, DSNs. Only automated classes
/// qualify — human mail can mention a bounce in passing without being
/// one, and OOO autoreplies stay human in tone.
fn is_cold_mail(email: &Email) -> bool {
    email.class.is_automated()
        && (email.flags.is_otp
            || is_bounce_tone(
                email,
                &email
                    .notes
                    .as_deref()
                    .map(str::to_lowercase)
                    .unwrap_or_default(),
            ))
}

fn is_bounce_tone(email: &Email, notes_lower: &str) -> bool {
    notes_lower.contains("bounce")
        || notes_lower.contains("dsn")
        || notes_lower.contains("rebond")
        || email.sender.address.starts_with("mailer-daemon")
}

/// The distinguishing failure of one bounce, read from its authored
/// note: which of the three bounces this is decides how its body
/// reads, so same-sender notices never collapse into one template.
/// The note contexts arrive in either language.
fn bounce_failure_reason(notes: &str) -> Option<&'static str> {
    let notes_lower = notes.to_lowercase();
    let notes_lower = notes_lower.as_str();
    if notes_lower.contains("pleine") || notes_lower.contains("mailbox is full") {
        Some("the recipient's mailbox is full")
    } else if notes_lower.contains("aucun destinataire")
        || notes_lower.contains("no such recipient")
        || notes_lower.contains("unknown recipient")
    {
        Some("no recipient of that address exists at the receiving domain")
    } else if notes_lower.contains("expir") || notes_lower.contains("timed out") {
        Some("the receiving server timed out before accepting the message")
    } else {
        None
    }
}

pub(crate) fn is_ooo_tone(notes_lower: &str) -> bool {
    notes_lower.contains("ooo")
        || notes_lower.contains("out of office")
        || notes_lower.contains("autoreply")
}

/// The 1-based issue number of this newsletter within its publication:
/// every address of the sender organization numbers one bulletin, so
/// two addresses of one org continue a single sequence. Person-sent
/// bulletins key on the sender address. Ordered by date then id so ties
/// stay deterministic.
fn newsletter_issue(index: &WorldIndex, email: &Email) -> Option<usize> {
    if email.class != EmailClass::Newsletter {
        return None;
    }
    let key = publication_key(email);
    let mut issues: Vec<&Email> = index
        .world
        .emails
        .iter()
        .filter(|other| other.class == EmailClass::Newsletter && publication_key(other) == key)
        .collect();
    issues.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
    issues
        .iter()
        .position(|other| other.id == email.id)
        .map(|position| position + 1)
}

fn publication_key(email: &Email) -> String {
    email
        .sender
        .organization
        .clone()
        .unwrap_or_else(|| email.sender.address.clone())
}

/// The publication's brand: the sending organization's name, or the
/// sender's display form for person-sent bulletins.
fn publication_name(index: &WorldIndex, email: &Email) -> String {
    match &email.sender.organization {
        Some(org_id) => index
            .orgs
            .get(org_id.as_str())
            .map(|org| org.name.clone())
            .unwrap_or_else(|| email.sender.alias.clone()),
        None => email.sender.alias.clone(),
    }
}

/// The sender's own mailing-list address: `-list` inserted before the
/// domain (news@x.example -> news-list@x.example).
pub(crate) fn own_list_address(address: &str) -> String {
    match address.rsplit_once('@') {
        Some((local, domain)) => format!("{local}-list@{domain}"),
        None => format!("{address}-list"),
    }
}

/// The subject line this email's spec card pins. Worlds carry the
/// subject on the thread (schema `Thread.subject_pinned`), never per
/// email: an opener keeps that line verbatim, and an in-thread reply
/// — human or automated — carries the thread's base subject with the
/// Re: prefix applied exactly once, the way a mail client answers.
/// An original allocated the empty subject shape pins the empty
/// string: the model never writes one on its own, so the shape lands
/// mechanically. Emails outside threads pin nothing else here.
fn thread_subject_pin(thread: Option<&Thread>, position: usize, email: &Email) -> Option<String> {
    if let Some(pinned) = thread?.subject_pinned.as_deref() {
        return Some(if position == 0 {
            pinned.to_string()
        } else {
            reply_subject_prefix(pinned)
        });
    }
    if position == 0
        && email.class == EmailClass::Personal
        && email.style_slot.subject_shape == "empty"
    {
        return Some(String::new());
    }
    None
}

/// The subject line's brief: pinned subjects verbatim; automated mail
/// gets a class-shaped notice brief; human mail keeps its note's
/// content clause unless the clause is authoring annotation, in which
/// case the linked matter names the topic instead. A subject shape
/// other than the clause-shaped default (words_3_5/empty) is directed
/// by its own prompt directive, so the brief must not force the
/// clause's shape on top of it — those shapes fall through to the
/// matter-based brief.
fn subject_brief(
    index: &WorldIndex,
    email: &Email,
    pinned: Option<&str>,
    forbidden: &[ForbiddenAlias],
) -> String {
    if let Some(pinned) = pinned {
        return pinned_subject_brief(pinned);
    }
    if email.class.is_automated() {
        return automated_subject_brief(index, email);
    }
    let shape_directed = matches!(
        email.style_slot.subject_shape.as_str(),
        "le_2_words" | "words_6_plus"
    );
    let clause = email
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
        .map(first_clause);
    match clause {
        Some(clause) if !shape_directed && !clause.is_empty() && !is_annotation_clause(clause) => {
            clause.to_string()
        }
        _ => fallback_subject_brief(index, email, forbidden),
    }
}

fn automated_subject_brief(index: &WorldIndex, email: &Email) -> String {
    let notes = email
        .notes
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    if email.otp.is_some() || email.flags.is_otp {
        return "a short verification-code notice (subject names the code's purpose)".to_string();
    }
    if is_bounce_tone(email, &notes) {
        return match bounce_failure_reason(&notes) {
            Some(reason) => {
                format!("undeliverable mail notice naming the failed recipient ({reason})")
            }
            None => "undeliverable mail notice naming the failed recipient".to_string(),
        };
    }
    if is_ooo_tone(&notes) {
        return "out-of-office notice naming the return date".to_string();
    }
    match email.class {
        EmailClass::Newsletter => match newsletter_issue(index, email) {
            Some(issue) => format!(
                "issue #{issue} of {}'s bulletin",
                publication_name(index, email)
            ),
            None => format!(
                "a new issue of {}'s bulletin",
                publication_name(index, email)
            ),
        },
        EmailClass::Transactional => {
            "receipt or confirmation naming the concrete thing".to_string()
        }
        EmailClass::Notification => "a brief system notice naming the event".to_string(),
        _ => "a brief automated system notice".to_string(),
    }
}

/// The first matter the email informs — the one listing its thread or
/// linking the email directly — names the topic when the note's clause
/// is unusable, gated by the email's evidence form: only name evidence
/// may carry the matter name; content evidence refers to the work's
/// substance, and chain-or-no evidence stays a plain thread follow-up.
/// A matter whose name would quote a forbidden surface is skipped: the
/// brief rides inside the spec section, and the subject it seeds must
/// stay legal for this email.
fn fallback_subject_brief(
    index: &WorldIndex,
    email: &Email,
    forbidden: &[ForbiddenAlias],
) -> String {
    index
        .world
        .matters
        .iter()
        .filter(|matter| {
            matter.threads.iter().any(|thread| thread == &email.thread)
                || matter.emails.iter().any(|link| link.email == email.id)
        })
        .map(|matter| match email.evidence {
            Some(Evidence::Name) => format!("a short note about {}", matter.name),
            Some(Evidence::Content) => format!(
                "a short note about the {} work",
                crate::expand::skeleton::vocabulary::distinctive_phrase(&matter.summary)
            ),
            _ => "a short follow-up note in an ongoing thread".to_string(),
        })
        .find(|brief| !forbidden.iter().any(|f| brief.contains(&f.surface)))
        .unwrap_or_else(|| "a short personal note".to_string())
}

/// The content clause of an authoring note: everything after the first
/// ';' (or, failing that, the first '.') is eval intent, not what the
/// email is about.
fn first_clause(notes: &str) -> &str {
    if let Some((head, _)) = notes.split_once(';') {
        return head.trim();
    }
    if let Some((head, _)) = notes.split_once('.') {
        return head.trim();
    }
    notes.trim()
}

fn compile_context_pack(
    index: &WorldIndex,
    email: &Email,
    thread: Option<&Thread>,
    position: usize,
) -> ContextPack {
    ContextPack {
        cast_directory: cast_directory(index),
        matters: matter_lines(index, email),
        timeline: timeline_lines(index, email),
        thread_state: thread_state_lines(index, email, thread, position),
    }
}

fn cast_directory(index: &WorldIndex) -> Vec<String> {
    let mut lines = Vec::new();
    for person in &index.world.cast.people {
        let org = person
            .canonical
            .organization
            .as_deref()
            .and_then(|id| index.orgs.get(id).copied());
        let affiliation = match (&person.canonical.role, org) {
            (Some(role), Some(org)) => format!("{} at {}", role, org.name),
            (Some(role), None) => role.clone(),
            (None, Some(org)) => org.name.clone(),
            (None, None) => "unaffiliated".to_string(),
        };
        let address = person
            .addresses
            .first()
            .map(String::as_str)
            .unwrap_or("no address");
        lines.push(format!(
            "{} · {} · {} · {}",
            person.id, person.canonical.name, affiliation, address
        ));
    }
    for org in &index.world.cast.organizations {
        let address = org
            .addresses
            .first()
            .map(String::as_str)
            .unwrap_or("no address");
        lines.push(format!(
            "{} · {} · {} · {}",
            org.id, org.name, org.domain, address
        ));
    }
    lines
}

fn matter_lines(index: &WorldIndex, email: &Email) -> Vec<String> {
    index
        .world
        .matters
        .iter()
        .filter(|matter| {
            matter.threads.iter().any(|t| t == &email.thread)
                || matter.emails.iter().any(|link| link.email == email.id)
        })
        .map(|matter| {
            format!(
                "{} · {} · threads: {}",
                matter.id,
                matter.name,
                matter.threads.join(", ")
            )
        })
        .collect()
}

fn timeline_lines(index: &WorldIndex, email: &Email) -> Vec<String> {
    let horizon = email.date.date_naive();
    index
        .world
        .timeline
        .events
        .iter()
        .filter(|event| event.date <= horizon)
        .map(|event| format!("{} · {} · {}", event.date, event.id, event.description))
        .collect()
}

fn thread_state_lines(
    index: &WorldIndex,
    email: &Email,
    thread: Option<&Thread>,
    position: usize,
) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(thread) = thread else {
        return lines;
    };
    for prior_id in thread.emails.iter().take(position) {
        let Some(prior) = index.emails.get(prior_id.as_str()).copied() else {
            continue;
        };
        let sender_name = prior
            .sender
            .person
            .as_deref()
            .or(prior.sender.organization.as_deref())
            .and_then(|id| index.entity_name(id))
            .unwrap_or(prior.sender.alias.as_str());
        let note = prior
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("no authoring note");
        lines.push(format!(
            "{} · {} · from {} · {}",
            prior.id,
            prior.date.date_naive(),
            sender_name,
            note
        ));
    }
    for table in index
        .value_tables
        .iter()
        .filter(|t| t.thread == email.thread)
    {
        if let Some(current) =
            applicable_value(&index.value_tables, &table.thread, &table.key, position)
        {
            lines.push(format!(
                "{}/{} (current): {}",
                table.thread, table.key, current
            ));
        }
    }
    lines
}
