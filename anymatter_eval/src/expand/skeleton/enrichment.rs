use super::super::{OrgHint, PersonHint, Roster};
use super::cast::pid;
use super::clocks::sender_zone;
use super::filler::{extend_note, slot};
use super::service_mail::ORG_ADDRESS_CAP;
use super::{base_email, hash_seed, org_participant, participant, DateMint};
use crate::schema::*;
use std::collections::{HashMap, HashSet};

/// Spam trio: invoice-zip phish (reply-to divergence + suspicious
/// archive), gift-card promo (reply-to divergence), domain-renewal
/// pressure. Spam is a flag; each class stays the real shape the spam
/// mimics. Senders are cast persons on lookalike domains so the tells
/// are manifest material, and the notes spell them out for the content
/// generator.
pub(super) fn mint_spam_trio(
    world: &mut World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    owner_id: &str,
    slots: &mut Vec<(String, String, String)>,
) {
    let shapes: [(&str, [&str; 2], EmailClass, &str); 3] = [
        (
            "IT Service Desk",
            [
                "invoice.desk@freemail.example",
                "billing.questions@freemail.example",
            ],
            EmailClass::Transactional,
            "PHISHING: fake invoice urging payment before a deadline; the attachment is a zip archive named like an invoice; the reply-to address diverges from the sender address — that divergence is the tell; mirrored spam flag",
        ),
        (
            "Rewards Desk",
            [
                "promotions@winbig.example",
                "claims@winbig.example",
            ],
            EmailClass::Newsletter,
            "SPAM: gift-card promotion with urgency framing and a prize claim; the reply-to address diverges from the sender; newsletter-shaped, spam flag",
        ),
        (
            "Domain Registry Services",
            [
                "domains@registrar-press.example",
                "renewals@registrar-press.example",
            ],
            EmailClass::Notification,
            "SPAM: domain-renewal pressure notice with a 48-hour deadline for a domain the studio does not own; spoofed registrar branding, spam flag",
        ),
    ];
    for (index, (display, addresses, class, note)) in shapes.iter().enumerate() {
        let id = format!("P{:02}", world.cast.people.len() + 1);
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                name: display.to_string(),
                organization: None,
                role: Some("oneoff".to_string()),
            },
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
            aliases: vec![Alias {
                form: display.to_string(),
                kind: AliasKind::DisplayName,
                emails: Vec::new(),
            }],
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
            zone: None,
        });
        let thread_id = format!("T{:03}", threads.len() + 1);
        let email_id = format!("E{:03}", emails.len() + 1);
        let attachments = if index == 0 {
            vec![Attachment {
                filename: format!("invoice_{:05}.zip", 48291 + index),
                mime: "application/zip".to_string(),
                size_kb: 118,
                suspicious: true,
            }]
        } else {
            Vec::new()
        };
        let reply_to = if index < 2 {
            Some(Participant {
                person: Some(id.clone()),
                organization: None,
                alias: display.to_string(),
                address: addresses[1].to_string(),
            })
        } else {
            None
        };
        let spam_sender = Participant {
            person: Some(id),
            organization: None,
            alias: display.to_string(),
            address: addresses[0].to_string(),
        };
        emails.push(Email {
            flags: Flags {
                spam: true,
                ..Flags::default()
            },
            reply_to,
            attachments,
            ..base_email(
                &email_id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(mint.next_service(), chrono::Utc),
                *class,
                spam_sender,
                vec![participant(world, owner_id)],
                Some(slot(slots, "note", &format!("note for {note}"))),
            )
        });
        threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![email_id],
            structure: None,
        });
    }
}

/// GitHub-style per-event notifications: the org sends from its
/// notifications@ address and the cc address carries the subscription
/// reason in its local part (mention@, review@, ...). Senders spread
/// across the saas orgs under the per-address cap.
pub(super) fn mint_reason_cc_notifications(
    world: &mut World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    owner_id: &str,
    slots: &mut Vec<(String, String, String)>,
    roster_orgs: &[OrgHint],
) {
    const REASONS: [&str; 5] = ["mention", "review", "assign", "ci_activity", "push"];
    let saas_domains: Vec<String> = roster_orgs
        .iter()
        .filter(|o| o.kind == "saas")
        .map(|o| o.domain.clone())
        .collect();
    let automated = |email: &Email| email.class.is_automated();
    for reason in REASONS {
        let mut best: Option<(String, String, usize)> = None;
        for org in world.cast.organizations.iter() {
            if !saas_domains.contains(&org.domain) {
                continue;
            }
            let notifications = org
                .addresses
                .iter()
                .find(|a| a.starts_with("notifications@"))
                .or_else(|| org.addresses.first())
                .cloned()
                .unwrap_or_default();
            if notifications.is_empty() {
                continue;
            }
            let load = emails
                .iter()
                .filter(|e| e.sender.address == notifications && automated(e))
                .count();
            if load >= ORG_ADDRESS_CAP {
                continue;
            }
            if best.as_ref().is_none_or(|(_, _, seen)| load < *seen) {
                best = Some((org.id.clone(), notifications, load));
            }
        }
        let Some((org_id, notifications, _)) = best else {
            continue;
        };
        let domain = world
            .cast
            .organizations
            .iter()
            .find(|o| o.id == org_id)
            .map(|o| o.domain.clone())
            .unwrap_or_default();
        let reason_address = format!("{reason}@noreply.{domain}");
        if let Some(org) = world.cast.organizations.iter_mut().find(|o| o.id == org_id) {
            if !org.addresses.contains(&reason_address) {
                org.addresses.push(reason_address.clone());
            }
        }
        let thread_id = format!("T{:03}", threads.len() + 1);
        let email_id = format!("E{:03}", emails.len() + 1);
        emails.push(Email {
            cc: vec![org_participant(world, &org_id, &reason_address)],
            ..base_email(
                &email_id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_service(),
                    chrono::Utc,
                ),
                EmailClass::Notification,
                org_participant(world, &org_id, &notifications),
                vec![participant(world, owner_id)],
                Some(slot(
                    slots,
                    "note",
                    &format!(
                        "note for a per-event notification from the project tool: a {reason}-reason notification; the cc address encodes the subscription reason and the subject uses the [repo] title pattern (class Notification, sent to the studio owner)"
                    ),
                )),
            )
        });
        threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![email_id],
            structure: None,
        });
    }
}

/// Crosslinks: the spine matter's opening thread and the last matter's
/// opening thread each donate one email to the other matter, so at
/// least two emails inform two matters (many-to-many ground truth).
pub(super) fn crosslink_matters(
    threads: &[Thread],
    matters: &mut [Matter],
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
) {
    if matters.len() < 2 {
        return;
    }
    let first_thread = |matter: &Matter| -> Option<&Thread> {
        matter
            .threads
            .iter()
            .find_map(|tid| threads.iter().find(|t| &t.id == tid))
            .filter(|t| !t.emails.is_empty())
    };
    let Some(spine) = first_thread(&matters[0]) else {
        return;
    };
    let Some(ops) = first_thread(&matters[matters.len() - 1]) else {
        return;
    };
    let pivot_a = spine.emails.last().unwrap().clone();
    let pivot_b = ops.emails.first().unwrap().clone();
    if pivot_a == pivot_b {
        return;
    }
    let ops_name = matters[matters.len() - 1].name.clone();
    let spine_name = matters[0].name.clone();
    matters[matters.len() - 1].emails.push(MatterEmail {
        email: pivot_a.clone(),
        primary: false,
    });
    matters[0].emails.push(MatterEmail {
        email: pivot_b.clone(),
        primary: false,
    });
    for (email_id, other) in [(pivot_a, ops_name), (pivot_b, spine_name)] {
        if let Some(email) = emails.iter().find(|e| e.id == email_id) {
            extend_note(
                email,
                slots,
                &format!(
                    "this email informs two matters: it also moves {other} forward — reference {other} only as context the sender already has, never its future dates or outcomes"
                ),
            );
        }
    }
}

const POSITIVE_MENTION_FLOOR: usize = 25;

#[derive(Clone)]
struct MentionCandidate {
    id: String,
    note: String,
}

fn person_mention_cands(
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    kind: &str,
    note: fn(&str) -> String,
) -> Vec<MentionCandidate> {
    roster
        .people
        .iter()
        .filter(|p| p.kind == kind && !p.trap)
        .filter_map(|p| {
            pid(person_ids, roster, &p.name, kind).map(|id| MentionCandidate {
                id,
                note: note(&p.name),
            })
        })
        .collect()
}

/// True when the entity (person or organization) is among the email's
/// sender, to, or cc participants.
fn involves(email: &Email, id: &str) -> bool {
    let person_hit = email.sender.person.as_deref() == Some(id)
        || email.to.iter().any(|p| p.person.as_deref() == Some(id))
        || email.cc.iter().any(|p| p.person.as_deref() == Some(id));
    let org_hit = email.sender.organization.as_deref() == Some(id)
        || email
            .to
            .iter()
            .any(|p| p.organization.as_deref() == Some(id))
        || email
            .cc
            .iter()
            .any(|p| p.organization.as_deref() == Some(id));
    person_hit || org_hit
}

/// True-positive entity mentions: client contacts, client and vendor
/// organizations, colleagues, and vendors discussed in human mail.
/// Categories interleave so consecutive mentions differ in kind; each
/// category carries its own fill-note phrasing.
pub(super) fn assign_positive_mentions(
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    org_ids: &HashMap<String, String>,
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
) {
    let owner = &roster.inbox_owner;
    let client_persons = person_mention_cands(roster, person_ids, "client", |name| {
        format!("names {name} (a client contact) in passing")
    });
    // Colleagues exclude the inbox owner (their own mail always
    // involves them).
    let colleague_ids: HashSet<String> = roster
        .people
        .iter()
        .filter(|p| p.kind == "studio" && p.name != *owner && !p.trap)
        .filter_map(|p| pid(person_ids, roster, &p.name, "studio"))
        .collect();
    let colleagues: Vec<MentionCandidate> =
        person_mention_cands(roster, person_ids, "studio", |name| {
            format!("mentions {name} (a studio colleague) by name")
        })
        .into_iter()
        .filter(|candidate| colleague_ids.contains(&candidate.id))
        .collect();
    let vendor_persons = person_mention_cands(roster, person_ids, "vendor", |name| {
        format!("references {name} (a vendor contact)")
    });
    let org_cands = |kind: &str, note: fn(&str) -> String| -> Vec<MentionCandidate> {
        roster
            .organizations
            .iter()
            .filter(|o| o.kind == kind)
            .filter_map(|o| {
                org_ids.get(&o.name).map(|id| MentionCandidate {
                    id: id.clone(),
                    note: note(&o.name),
                })
            })
            .collect()
    };
    let client_orgs = org_cands("client", |name| {
        format!("discusses {name} (a client organization)")
    });
    let vendor_orgs = org_cands("vendor", |name| format!("brings up {name} (a vendor)"));
    let buckets = [
        client_persons,
        client_orgs,
        colleagues,
        vendor_persons,
        vendor_orgs,
    ];
    let total: usize = buckets.iter().map(Vec::len).sum();
    if total == 0 {
        return;
    }
    let mut candidates = Vec::with_capacity(total);
    let max_len = buckets.iter().map(Vec::len).max().unwrap_or(0);
    for index in 0..max_len {
        for bucket in &buckets {
            if let Some(candidate) = bucket.get(index) {
                candidates.push(candidate.clone());
            }
        }
    }
    let eligible: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            matches!(e.class, EmailClass::Personal | EmailClass::Calendar)
                && e.sender.person.is_some()
                && e.mentions.is_empty()
        })
        .map(|(index, _)| index)
        .collect();
    let mut assigned = 0usize;
    let mut cursor = 0usize;
    for (position, &index) in eligible.iter().enumerate() {
        if position % 3 == 2 && assigned >= POSITIVE_MENTION_FLOOR {
            continue;
        }
        let pick = (0..candidates.len())
            .map(|offset| (cursor + offset) % candidates.len())
            .find(|&ci| !involves(&emails[index], &candidates[ci].id));
        let Some(pick) = pick else { continue };
        cursor = (pick + 1) % candidates.len();
        let candidate = candidates[pick].clone();
        let email = &mut emails[index];
        if !email.mentions.contains(&candidate.id) {
            email.mentions.push(candidate.id.clone());
            extend_note(email, slots, &format!("the prose also {}", candidate.note));
            assigned += 1;
        }
    }
}

fn push_claim(claims: &mut Vec<(String, Vec<String>)>, surface: String, id: String) {
    match claims.iter_mut().find(|(form, _)| *form == surface) {
        Some((_, ids)) => {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        None => claims.push((surface, vec![id])),
    }
}

/// All word-boundary-bounded occurrences of `needle` in `haystack`,
/// both already case-folded — the same containment semantics the
/// generate layer's surface scanners use, so a matter name "names" an
/// entity exactly when the rendered prose would.
fn bounded_ranges(haystack: &[char], needle: &[char]) -> Vec<(usize, usize)> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Vec::new();
    }
    (0..=haystack.len() - needle.len())
        .filter(|&start| {
            let end = start + needle.len();
            haystack[start..end] == needle[..]
                && (start == 0 || !haystack[start - 1].is_alphanumeric())
                && (end >= haystack.len() || !haystack[end].is_alphanumeric())
        })
        .map(|start| (start, start + needle.len()))
        .collect()
}

/// Matter-name mention completion. Roster-drawn matter names often
/// carry a cast entity's surface ("Fondation Rivière annual report"
/// names the client org), and name-evidenced member notes thread the
/// matter name into the prose — so such an email will name that
/// entity. The mention must therefore exist in the manifest ground
/// truth, and designation lifts the cast-leakage ban the note's own
/// matter reference would otherwise trip. Runs over the FINAL matters
/// (after the evidence dial) and mints only for members whose note
/// names the matter: a member evidenced by content or chain — or not
/// evidenced at all — never writes the matter name, so it never names
/// the entity through it. Only unambiguous surfaces mint: forms
/// claimed by several entities (collision twins, cross-kind homonyms)
/// and traps are skipped — never guess. Skeleton surface forms are
/// fill tokens, so the scan matches roster names (the strings the fill
/// pins verbatim) against the literal matter names, participants and
/// existing mentions are never duplicated, and new ids append sorted
/// for determinism.
pub(super) fn complete_matter_mentions(
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    org_ids: &HashMap<String, String>,
    world: &mut World,
    slots: &[(String, String, String)],
) {
    let mut claims: Vec<(String, Vec<String>)> = Vec::new();
    for org in &roster.organizations {
        if let Some(id) = org_ids.get(&org.name) {
            push_claim(&mut claims, org.name.to_lowercase(), id.clone());
        }
    }
    for person in &roster.people {
        if let Some(id) = pid(person_ids, roster, &person.name, &person.kind) {
            push_claim(&mut claims, person.name.to_lowercase(), id.clone());
        }
    }
    let World {
        cast,
        matters,
        emails,
        ..
    } = world;
    let trap_ids: HashSet<&str> = cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();
    let scannable: Vec<(&str, &str)> = claims
        .iter()
        .filter(|(_, ids)| ids.len() == 1 && !trap_ids.contains(ids[0].as_str()))
        .map(|(surface, ids)| (surface.as_str(), ids[0].as_str()))
        .collect();
    for email in emails.iter_mut() {
        let mut additions: Vec<String> = Vec::new();
        for matter in matters.iter() {
            let linked = matter.threads.iter().any(|t| t == &email.thread)
                || matter.emails.iter().any(|link| link.email == email.id);
            if !linked || !note_names_matter(slots, &email.notes, &matter.name) {
                continue;
            }
            let hay: Vec<char> = matter.name.to_lowercase().chars().collect();
            let mut hits: Vec<(usize, usize, &str)> = Vec::new();
            for (surface, id) in &scannable {
                let needle: Vec<char> = surface.chars().collect();
                for (start, end) in bounded_ranges(&hay, &needle) {
                    hits.push((start, end, id));
                }
            }
            // A shorter surface nested inside a longer hit ("Marc" in
            // "Marc Tremblay") is not an independent naming — the
            // matter names the longer form only.
            for hit in &hits {
                if additions.iter().any(|added| added == hit.2)
                    || hits.iter().any(|bigger| {
                        (bigger.1 - bigger.0) > (hit.1 - hit.0)
                            && bigger.0 <= hit.0
                            && hit.1 <= bigger.1
                    })
                {
                    continue;
                }
                additions.push(hit.2.to_string());
            }
        }
        additions.retain(|id| !involves(email, id) && !email.mentions.contains(id));
        additions.sort();
        additions.dedup();
        email.mentions.extend(additions);
    }
}

// -- corpus-v2 evidence dial (docs/spec-112-corpus-v2.md §5, docs/
//    style-guide-realism.md §2) --

/// Shares of the matters per evidence profile. The mix sits inside the
/// style guide's §2 bands; the small-matter rounding (a one-member
/// matter evidences its single member at ANY nonzero rate) means the
/// overall rate knob turns on the profile mix, not the member rate.
const PROFILE_QUOTAS: [(EvidenceProfile, f64); 3] = [
    (EvidenceProfile::FullyEvidenced, 0.25),
    (EvidenceProfile::Loose, 0.55),
    (EvidenceProfile::NearlyMute, 0.20),
];
/// Member-evidence rate inside a loose matter (band 0.65–0.80).
const LOOSE_MEMBER_RATE: f64 = 0.65;
/// Member-evidence rate inside a nearly-mute matter (band 0.10–0.30).
const NEARLY_MUTE_MEMBER_RATE: f64 = 0.15;
/// Form mix among a matter's evidenced members.
const FORM_QUOTAS: [(Evidence, f64); 3] = [
    (Evidence::Name, 0.40),
    (Evidence::Chain, 0.30),
    (Evidence::Content, 0.30),
];
/// A fully-evidenced matter with at least this many members must
/// carry all three evidence forms.
const ALL_FORMS_FLOOR: usize = 6;

fn profile_label(profile: EvidenceProfile) -> &'static str {
    match profile {
        EvidenceProfile::FullyEvidenced => "fully_evidenced",
        EvidenceProfile::Loose => "loose",
        EvidenceProfile::NearlyMute => "nearly_mute",
    }
}

fn label_profile(label: &str) -> EvidenceProfile {
    match label {
        "fully_evidenced" => EvidenceProfile::FullyEvidenced,
        "nearly_mute" => EvidenceProfile::NearlyMute,
        _ => EvidenceProfile::Loose,
    }
}

fn evidence_label(evidence: Evidence) -> &'static str {
    match evidence {
        Evidence::Name => "name",
        Evidence::Chain => "chain",
        Evidence::Content => "content",
    }
}

fn evidence_slot(evidence: Evidence) -> usize {
    match evidence {
        Evidence::Name => 0,
        Evidence::Chain => 1,
        Evidence::Content => 2,
    }
}

fn quota_count(label: &str, items: &[(String, f64)], count: usize) -> usize {
    crate::census::exact_allocation(items, count)
        .iter()
        .filter(|draw| draw.as_str() == label)
        .count()
}

/// The fill context of an email's note slot; None when the note is
/// absent or already literal prose.
fn note_context<'a>(
    slots: &'a [(String, String, String)],
    notes: &Option<String>,
) -> Option<&'a str> {
    let key = notes.as_deref()?.strip_prefix("{{k:")?.strip_suffix("}}")?;
    slots
        .iter()
        .find(|(slot_key, _, _)| slot_key == key)
        .map(|(_, _, context)| context.as_str())
}

/// Case-insensitive containment — the same surface semantics the
/// probe and the generate layer's scans use for "the note names the
/// matter".
fn note_names_matter(
    slots: &[(String, String, String)],
    notes: &Option<String>,
    matter_name: &str,
) -> bool {
    note_context(slots, notes)
        .is_some_and(|context| context.to_lowercase().contains(&matter_name.to_lowercase()))
}

/// Matters counted by any strict-count query (emails-of-matter or
/// threads-of-matter directly followed by count): their answers must
/// be reader-derivable, so they are forced fully evidenced.
fn strict_count_matters(queries: &[Query]) -> HashSet<String> {
    let mut strict = HashSet::new();
    for query in queries {
        for pair in query.lookup.steps.windows(2) {
            match pair {
                [LookupStep::EmailsOfMatter { matter }, LookupStep::Count]
                | [LookupStep::ThreadsOfMatter { matter }, LookupStep::Count] => {
                    strict.insert(matter.clone());
                }
                _ => {}
            }
        }
    }
    strict
}

fn evidence_hash(matter_id: &str, email_id: &str) -> u64 {
    mixed_hash(&format!("{matter_id}:{email_id}"))
}

/// Profile per matter: strict-count matters are forced fully
/// evidenced, the rest draw the 25/60/15 quota (matters consumed
/// sorted by id, shuffled allocation — deterministic).
fn profile_assignments(
    world: &World,
    strict: &HashSet<String>,
) -> HashMap<String, EvidenceProfile> {
    let mut ids: Vec<String> = world.matters.iter().map(|m| m.id.clone()).collect();
    ids.sort();
    let flexible: Vec<&String> = ids.iter().filter(|id| !strict.contains(*id)).collect();
    let weights: Vec<(String, f64)> = PROFILE_QUOTAS
        .iter()
        .map(|(profile, weight)| (profile_label(*profile).to_string(), *weight))
        .collect();
    let draws = shuffled_allocation(&weights, flexible.len(), "evidence-profile");
    let mut out = HashMap::new();
    let mut flexible_at = 0usize;
    for id in ids {
        if strict.contains(&id) {
            out.insert(id, EvidenceProfile::FullyEvidenced);
        } else {
            let draw = draws
                .get(flexible_at)
                .cloned()
                .unwrap_or_else(|| "loose".to_string());
            flexible_at += 1;
            out.insert(id, label_profile(&draw));
        }
    }
    out
}

/// The anchoring dial, over the FINAL matters (it runs after the gold
/// layer, which replaces world.matters wholesale): profiles land on
/// the matters, each member draws its evidence form under the
/// profile's dial and the 40/30/30 form mix, and every newly
/// evidenced member's note gains the reference-form directive the
/// model writes from. Members whose note already names the matter
/// (the crosslink pivots) are name-evidenced by construction.
pub(super) fn apply_evidence_dial(world: &mut World, slots: &mut [(String, String, String)]) {
    let strict = strict_count_matters(&world.queries);
    let profiles = profile_assignments(world, &strict);
    let World {
        matters, emails, ..
    } = world;
    for matter in matters.iter_mut() {
        matter.evidence_profile = profiles.get(&matter.id).copied();
    }
    for matter in matters.iter() {
        for link in &matter.emails {
            let Some(email) = emails.iter_mut().find(|e| e.id == link.email) else {
                continue;
            };
            if email.evidence.is_none() && note_names_matter(slots, &email.notes, &matter.name) {
                email.evidence = Some(Evidence::Name);
                brief_name_form(email, slots, matter);
            }
        }
    }
    let index_of: HashMap<String, usize> = emails
        .iter()
        .enumerate()
        .map(|(index, email)| (email.id.clone(), index))
        .collect();
    let mut order: Vec<usize> = (0..matters.len()).collect();
    order.sort_by(|&a, &b| matters[a].id.cmp(&matters[b].id));
    for &matter_at in &order {
        dial_matter_members(&matters[matter_at], &index_of, emails, slots);
    }
    // Members no matter evidenced keep their notes anchor-free; the
    // directive holds the fill to that.
    let matter_members: HashSet<&str> = matters
        .iter()
        .flat_map(|matter| matter.emails.iter().map(|link| link.email.as_str()))
        .collect();
    for email in emails.iter_mut() {
        if email.evidence.is_none() && matter_members.contains(email.id.as_str()) {
            extend_note(
                email,
                slots,
                "this email never names the ongoing work it belongs to — no project or matter name, no short form of one; the topic stays implicit",
            );
        }
    }
}

/// Brief a name-evidenced member: a sanctioned matter-referring shape
/// (stable hash pick, the email's language) rendered with the matter's
/// short reference form — the shape a reader actually meets in mail,
/// and the form the evidence surface set accepts.
fn brief_name_form(email: &Email, slots: &mut [(String, String, String)], matter: &Matter) {
    let shapes = super::vocabulary::matter_shapes(email.language);
    if shapes.is_empty() {
        return;
    }
    let shape = shapes[(mixed_hash(&email.id) % shapes.len() as u64) as usize];
    let anchor = super::vocabulary::short_matter_name(&matter.name);
    extend_note(
        email,
        slots,
        &format!(
            "refer to this work naturally using a phrase like '{}'",
            super::vocabulary::render(shape, &anchor)
        ),
    );
}

/// One matter's member dial: hit the profile's member-evidence quota
/// by exact count (lowest salted hashes fire among the un-evidenced),
/// split the evidenced members into name/chain/content under the
/// structural chain rule, then brief each newly evidenced member with
/// its reference form.
fn dial_matter_members(
    matter: &Matter,
    index_of: &HashMap<String, usize>,
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
) {
    let Some(profile) = matter.evidence_profile else {
        return;
    };
    let mut member_ids: Vec<&str> = matter
        .emails
        .iter()
        .map(|link| link.email.as_str())
        .filter(|id| index_of.contains_key(*id))
        .collect();
    member_ids.sort_unstable();
    member_ids.dedup();
    if member_ids.is_empty() {
        return;
    }
    let rate = match profile {
        EvidenceProfile::FullyEvidenced => 1.0,
        EvidenceProfile::Loose => LOOSE_MEMBER_RATE,
        EvidenceProfile::NearlyMute => NEARLY_MUTE_MEMBER_RATE,
    };
    let member_weights = [
        ("evidenced".to_string(), rate),
        ("none".to_string(), 1.0 - rate),
    ];
    let target = quota_count("evidenced", &member_weights, member_ids.len());
    let already: Vec<&str> = member_ids
        .iter()
        .copied()
        .filter(|id| emails[index_of[*id]].evidence.is_some())
        .collect();
    let mut unranked: Vec<(u64, &str)> = member_ids
        .iter()
        .copied()
        .filter(|id| emails[index_of[*id]].evidence.is_none())
        .map(|id| (evidence_hash(&matter.id, id), id))
        .collect();
    unranked.sort_unstable();
    let newly: Vec<&str> = unranked
        .into_iter()
        .take(target.saturating_sub(already.len()))
        .map(|(_, id)| id)
        .collect();
    let mut evidenced = already;
    evidenced.extend(newly.iter().copied());
    assign_evidence_forms(matter, profile, &evidenced, &newly, index_of, emails);
    let phrase = super::vocabulary::distinctive_phrase(&matter.summary);
    for id in &newly {
        let email = &mut emails[index_of[*id]];
        match email.evidence {
            Some(Evidence::Name) => brief_name_form(email, slots, matter),
            Some(Evidence::Content) => extend_note(
                email,
                slots,
                &format!(
                    "refer to this work by its substance only (the {phrase} work) — do NOT use its name"
                ),
            ),
            Some(Evidence::Chain) => extend_note(
                email,
                slots,
                "refer to this work only through the thread ('following up', 'as discussed') — do NOT use its name",
            ),
            None => {}
        }
    }
}

/// Two-phase form assignment over one matter's evidenced members:
/// chains land only on members sharing a thread with another
/// evidenced member of the same matter (each thread keeps at least one
/// name/content anchor), the rest split name/content by quota, and a
/// fully-evidenced matter at or above ALL_FORMS_FLOOR members must
/// show all three forms.
fn assign_evidence_forms(
    matter: &Matter,
    profile: EvidenceProfile,
    evidenced: &[&str],
    newly: &[&str],
    index_of: &HashMap<String, usize>,
    emails: &mut [Email],
) {
    if newly.is_empty() {
        return;
    }
    let mut fixed_counts = [0usize; 3];
    for id in evidenced {
        if !newly.contains(id) {
            if let Some(evidence) = emails[index_of[*id]].evidence {
                fixed_counts[evidence_slot(evidence)] += 1;
            }
        }
    }
    let form_weights: Vec<(String, f64)> = FORM_QUOTAS
        .iter()
        .map(|(evidence, weight)| (evidence_label(*evidence).to_string(), *weight))
        .collect();
    let name_target = quota_count("name", &form_weights, evidenced.len());
    let chain_target = quota_count("chain", &form_weights, evidenced.len());
    let mut thread_peers: HashMap<String, usize> = HashMap::new();
    for &id in evidenced {
        *thread_peers
            .entry(emails[index_of[id]].thread.clone())
            .or_default() += 1;
    }
    let mut chain_picks: Vec<&str> = Vec::new();
    if chain_target > fixed_counts[1] {
        let mut chains_in_thread: HashMap<String, usize> = HashMap::new();
        for &id in evidenced {
            if emails[index_of[id]].evidence == Some(Evidence::Chain) {
                *chains_in_thread
                    .entry(emails[index_of[id]].thread.clone())
                    .or_default() += 1;
            }
        }
        let mut candidates: Vec<(u64, &str)> = newly
            .iter()
            .copied()
            .filter(|id| {
                thread_peers
                    .get(&emails[index_of[*id]].thread)
                    .copied()
                    .unwrap_or(0)
                    >= 2
            })
            .map(|id| (evidence_hash(&matter.id, id), id))
            .collect();
        candidates.sort_unstable();
        for (_, id) in candidates {
            if fixed_counts[1] + chain_picks.len() >= chain_target {
                break;
            }
            let thread = emails[index_of[id]].thread.clone();
            let peers = thread_peers.get(&thread).copied().unwrap_or(0);
            let chains = chains_in_thread.get(&thread).copied().unwrap_or(0);
            if chains < peers.saturating_sub(1) {
                chain_picks.push(id);
                *chains_in_thread.entry(thread).or_default() += 1;
            }
        }
    }
    let mut rest: Vec<&str> = newly
        .iter()
        .copied()
        .filter(|id| !chain_picks.contains(id))
        .collect();
    rest.sort_by_key(|id| evidence_hash(&matter.id, id));
    let name_need = name_target.saturating_sub(fixed_counts[0]);
    for (position, id) in rest.iter().enumerate() {
        let form = if position < name_need {
            Evidence::Name
        } else {
            Evidence::Content
        };
        emails[index_of[*id]].evidence = Some(form);
    }
    for id in &chain_picks {
        emails[index_of[*id]].evidence = Some(Evidence::Chain);
    }
    if profile == EvidenceProfile::FullyEvidenced && evidenced.len() >= ALL_FORMS_FLOOR {
        enforce_all_forms(
            matter,
            evidenced,
            newly,
            &chain_picks,
            &thread_peers,
            index_of,
            emails,
        );
    }
}

/// All-three-forms guarantee for a big fully-evidenced matter: when a
/// form is missing, flip the lowest-hash newly-evidenced member from
/// the best-stocked other form; a forced chain additionally requires a
/// thread with two evidenced members.
fn enforce_all_forms(
    matter: &Matter,
    evidenced: &[&str],
    newly: &[&str],
    chain_picks: &[&str],
    thread_peers: &HashMap<String, usize>,
    index_of: &HashMap<String, usize>,
    emails: &mut [Email],
) {
    let mut by_hash: Vec<&str> = newly.to_vec();
    by_hash.sort_by_key(|id| evidence_hash(&matter.id, id));
    let form_counts = |emails: &[Email]| -> [usize; 3] {
        let mut counts = [0usize; 3];
        for &id in evidenced {
            if let Some(evidence) = emails[index_of[id]].evidence {
                counts[evidence_slot(evidence)] += 1;
            }
        }
        counts
    };
    let flip_lowest = |emails: &mut [Email], from: Evidence, to: Evidence| -> bool {
        for &id in &by_hash {
            if emails[index_of[id]].evidence == Some(from) {
                emails[index_of[id]].evidence = Some(to);
                return true;
            }
        }
        false
    };
    if form_counts(emails)[1] == 0 {
        let candidate = by_hash.iter().copied().find(|&id| {
            !chain_picks.contains(&id)
                && thread_peers
                    .get(&emails[index_of[id]].thread)
                    .copied()
                    .unwrap_or(0)
                    >= 2
        });
        if let Some(id) = candidate {
            emails[index_of[id]].evidence = Some(Evidence::Chain);
        }
    }
    if form_counts(emails)[0] == 0 && !flip_lowest(emails, Evidence::Content, Evidence::Name) {
        flip_lowest(emails, Evidence::Chain, Evidence::Name);
    }
    if form_counts(emails)[2] == 0 && !flip_lowest(emails, Evidence::Name, Evidence::Content) {
        flip_lowest(emails, Evidence::Chain, Evidence::Content);
    }
}

struct AliasPin {
    person: String,
    kind: AliasKind,
    form: String,
    index: usize,
}

/// Pins the owner's canonical and initials forms plus the client core's
/// canonical forms to specific emails. An initials pin rewrites the
/// participant's surface alias on that email so the pin holds verbatim.
pub(super) fn pin_core_aliases(
    world: &mut World,
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
    owner_id: &str,
) {
    let participation = |person_id: &str| -> Vec<usize> {
        emails
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.sender.person.as_deref() == Some(person_id)
                    || e.to.iter().any(|p| p.person.as_deref() == Some(person_id))
            })
            .map(|(index, _)| index)
            .collect()
    };
    let initials_of = |people: &[Person], id: &str| -> Option<String> {
        people
            .iter()
            .find(|p| p.id == id)?
            .aliases
            .iter()
            .find(|a| a.kind == AliasKind::Initials)
            .map(|a| a.form.clone())
    };
    let mut pins: Vec<AliasPin> = Vec::new();
    let owner_mails = participation(owner_id);
    if let Some(&first) = owner_mails.first() {
        pins.push(AliasPin {
            person: owner_id.to_string(),
            kind: AliasKind::DisplayName,
            form: world
                .cast
                .people
                .iter()
                .find(|p| p.id == owner_id)
                .and_then(|p| p.aliases.first())
                .map(|a| a.form.clone())
                .unwrap_or_default(),
            index: first,
        });
        let initials_email = owner_mails
            .iter()
            .copied()
            .find(|&i| i != first && emails[i].sender.person.as_deref() == Some(owner_id))
            .or_else(|| owner_mails.iter().copied().find(|&i| i != first));
        if let (Some(index), Some(form)) =
            (initials_email, initials_of(&world.cast.people, owner_id))
        {
            pins.push(AliasPin {
                person: owner_id.to_string(),
                kind: AliasKind::Initials,
                form,
                index,
            });
        }
    }
    let clients: Vec<String> = world
        .cast
        .people
        .iter()
        .filter(|p| !p.trap && p.canonical.role.as_deref() == Some("client"))
        .map(|p| p.id.clone())
        .collect();
    for client in clients.iter().take(3) {
        let mails = participation(client);
        let Some(&first) = mails.first() else {
            continue;
        };
        pins.push(AliasPin {
            person: client.clone(),
            kind: AliasKind::DisplayName,
            form: world
                .cast
                .people
                .iter()
                .find(|p| &p.id == client)
                .and_then(|p| p.aliases.first())
                .map(|a| a.form.clone())
                .unwrap_or_default(),
            index: first,
        });
        if let (Some(&second), Some(form)) = (mails.get(1), initials_of(&world.cast.people, client))
        {
            pins.push(AliasPin {
                person: client.clone(),
                kind: AliasKind::Initials,
                form,
                index: second,
            });
        }
    }
    for pin in pins {
        let email_id = emails[pin.index].id.clone();
        if pin.kind == AliasKind::Initials {
            let rewritten = {
                let email = &mut emails[pin.index];
                let target = if email.sender.person.as_deref() == Some(&pin.person) {
                    Some(&mut email.sender)
                } else {
                    email
                        .to
                        .iter_mut()
                        .find(|p| p.person.as_deref() == Some(&pin.person))
                };
                match target {
                    Some(participant) if participant.alias != pin.form => {
                        participant.alias = pin.form.clone();
                        true
                    }
                    Some(_) => true,
                    None => false,
                }
            };
            if !rewritten {
                continue;
            }
            extend_note(
                &emails[pin.index],
                slots,
                "this email addresses the participant by their initials alias form",
            );
        }
        if let Some(person) = world.cast.people.iter_mut().find(|p| p.id == pin.person) {
            if let Some(alias) = person.aliases.iter_mut().find(|a| a.kind == pin.kind) {
                if !alias.emails.contains(&email_id) {
                    alias.emails.push(email_id);
                }
            }
        }
    }
}

/// Secondary alias taxonomy: a nickname for the inbox owner, a typo
/// near-miss for a client, a formal title for a professional. Each form
/// is a fill slot, registered as a new alias, and pinned to an email
/// whose participant surface rewrites to it (the pin-holds-verbatim
/// contract).
pub(super) fn emit_secondary_alias_forms(
    world: &mut World,
    emails: &mut [Email],
    slots: &mut Vec<(String, String, String)>,
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    owner_id: &str,
) {
    let try_pin = |world: &mut World,
                   emails: &mut [Email],
                   slots: &mut Vec<(String, String, String)>,
                   person_id: &str,
                   kind: AliasKind,
                   kind_name: &str,
                   context: String|
     -> bool {
        let Some(person) = world.cast.people.iter().find(|p| p.id == person_id) else {
            return false;
        };
        if person.collision_group.is_some() || person.trap {
            return false;
        }
        let already_pinned: HashSet<&String> = person
            .aliases
            .iter()
            .flat_map(|a| a.emails.iter())
            .collect();
        let Some(index) = emails
            .iter()
            .enumerate()
            .find(|(_, e)| {
                !already_pinned.contains(&e.id)
                    && (e.sender.person.as_deref() == Some(person_id)
                        || e.to.iter().any(|p| p.person.as_deref() == Some(person_id)))
            })
            .map(|(index, _)| index)
        else {
            return false;
        };
        let form = slot(slots, kind_name, &context);
        {
            let email = &mut emails[index];
            let target = if email.sender.person.as_deref() == Some(person_id) {
                Some(&mut email.sender)
            } else {
                email
                    .to
                    .iter_mut()
                    .find(|p| p.person.as_deref() == Some(person_id))
            };
            if let Some(participant) = target {
                participant.alias = form.clone();
            }
        }
        let email_id = emails[index].id.clone();
        extend_note(
            &emails[index],
            slots,
            &format!("this email addresses the participant by their {kind_name} alias form"),
        );
        if let Some(person) = world.cast.people.iter_mut().find(|p| p.id == person_id) {
            person.aliases.push(Alias {
                form,
                kind,
                emails: vec![email_id],
            });
        }
        true
    };

    // Nickname: the inbox owner, in a colleague's mail.
    try_pin(
        world,
        emails,
        slots,
        owner_id,
        AliasKind::Nickname,
        "nickname",
        format!(
            "a short one-word nickname colleagues use for {} (derived from their first name, not their real name, not their initials)",
            roster.inbox_owner
        ),
    );
    // Typo near-miss: the first client it fits.
    for client in roster
        .people
        .iter()
        .filter(|p| p.kind == "client" && !p.trap)
    {
        let Some(id) = pid(person_ids, roster, &client.name, "client") else {
            continue;
        };
        if try_pin(
            world,
            emails,
            slots,
            &id,
            AliasKind::Typo,
            "typo",
            format!(
                "a near-miss misspelling of {} — change, drop, or swap exactly one letter, keeping the name recognizable",
                client.name
            ),
        ) {
            break;
        }
    }
    // Formal title: a professional — vendors first, then the wider
    // client bench.
    let mut professionals: Vec<&PersonHint> = roster
        .people
        .iter()
        .filter(|p| p.kind == "vendor" && !p.trap)
        .collect();
    professionals.extend(
        roster
            .people
            .iter()
            .filter(|p| p.kind == "client" && !p.trap)
            .skip(1),
    );
    for professional in professionals {
        let Some(id) = pid(person_ids, roster, &professional.name, &professional.kind) else {
            continue;
        };
        if try_pin(
            world,
            emails,
            slots,
            &id,
            AliasKind::Formal,
            "formal",
            format!(
                "the formal titled form of {} for official correspondence: their exact name prefixed with one professional title such as \"M. \", \"Dr \", or \"Mme \"",
                professional.name
            ),
        ) {
            break;
        }
    }
}

/// Calendar mail gets its iCalendar method (every 5th is a
/// cancellation, forced to at least one) and OTP mail gets its code
/// shape; both append the render contract to the fill note. Every
/// calendar email then mints its own dedicated timeline event, dated
/// after the email, and references it — an invite always speaks about
/// the meeting it schedules, never about whatever past events happen to
/// be visible. Cancels get their own event too (the meeting slot being
/// called off): same-thread pairing is structurally awkward in this
/// mint order because methods are only assigned over the final email
/// set, after matter linkage has already pinned thread membership.
pub(super) fn enrich_calendar_and_otp(
    world: &mut World,
    emails: &mut [Email],
    slots: &mut Vec<(String, String, String)>,
) {
    let mut calendar_seen = 0usize;
    let mut otp_seen = 0usize;
    for email in emails.iter_mut() {
        if email.class == EmailClass::Calendar {
            calendar_seen += 1;
            let method = if calendar_seen % 5 == 3 {
                CalendarMethod::Cancel
            } else {
                CalendarMethod::Request
            };
            if method == CalendarMethod::Cancel {
                extend_note(
                    email,
                    slots,
                    "this invitation was later cancelled (calendar METHOD: CANCEL)",
                );
            }
            email.method = Some(method);
        }
        if email.flags.is_otp {
            otp_seen += 1;
            let shape = if otp_seen.is_multiple_of(2) {
                OtpShape {
                    format: OtpFormat::Alnum8,
                    placement: OtpPlacement::Body,
                }
            } else {
                OtpShape {
                    format: OtpFormat::Digits6,
                    placement: OtpPlacement::Subject,
                }
            };
            let guidance = match (&shape.format, &shape.placement) {
                (OtpFormat::Digits6, OtpPlacement::Subject) => {
                    "the passcode is a 6-digit numeric code that ALSO appears in the subject line"
                }
                (OtpFormat::Digits6, OtpPlacement::Body) => {
                    "the passcode is a 6-digit numeric code shown only in the body"
                }
                (OtpFormat::Alnum8, OtpPlacement::Subject) => {
                    "the passcode is an 8-character alphanumeric code that ALSO appears in the subject line"
                }
                (OtpFormat::Alnum8, OtpPlacement::Body) => {
                    "the passcode is an 8-character alphanumeric code shown only in the body"
                }
            };
            extend_note(email, slots, guidance);
            email.otp = Some(shape);
        }
    }
    if calendar_seen > 0
        && !emails
            .iter()
            .any(|e| e.method == Some(CalendarMethod::Cancel))
    {
        if let Some(email) = emails
            .iter_mut()
            .rev()
            .find(|e| e.class == EmailClass::Calendar)
        {
            email.method = Some(CalendarMethod::Cancel);
        }
    }
    mint_calendar_events(world, emails, slots);
}

/// One dedicated future-dated timeline event per calendar email: the
/// meeting the invite schedules (or the cancel calls off), dated
/// 1..=10 days after the email from the id-derived seed, continuing the
/// roster's EV id sequence. The description is a fill slot — roster
/// events get their descriptions from the roster call, minted events
/// from the fill call. The event also carries the meeting's local
/// start/end window in the organizer's zone — the single source both
/// the invitation prose and the DTSTART/DTEND derivation consume, so
/// body-stated times and machine times agree by construction.
fn mint_calendar_events(
    world: &mut World,
    emails: &mut [Email],
    slots: &mut Vec<(String, String, String)>,
) {
    let mut next_index = world.timeline.events.len() + 1;
    for email in emails.iter_mut() {
        if email.class != EmailClass::Calendar {
            continue;
        }
        let seed = hash_seed(&email.id);
        let date = email.date.date_naive() + chrono::Duration::days(1 + (seed % 10) as i64);
        let event_id = format!("EV{next_index:02}");
        next_index += 1;
        let (local_start, local_end) = meeting_local_times(&event_id);
        let organizer_zone = sender_zone(world, email);
        let description = slot(
            slots,
            "note",
            &format!(
                "one short sentence describing the meeting itself (timeline event {event_id}: what it is about and who takes part; no date)"
            ),
        );
        world.timeline.events.push(Event {
            id: event_id.clone(),
            date,
            description,
            key: None,
            local_start: Some(local_start.clone()),
            local_end: Some(local_end.clone()),
            zone: Some(organizer_zone),
        });
        email.event_refs.push(event_id.clone());
        let claim = if email.method == Some(CalendarMethod::Cancel) {
            format!(
                "this cancellation calls off the meeting that was scheduled for {date} \
                 from {local_start} to {local_end} local time (timeline event {event_id})"
            )
        } else {
            format!(
                "this invitation schedules a meeting on {date} from {local_start} to \
                 {local_end} local time; state those times in the body exactly as given \
                 (timeline event {event_id})"
            )
        };
        extend_note(email, slots, &claim);
    }
}

/// Deterministic meeting window for a minted calendar event: a start
/// inside business hours at half-hour granularity and a 30-120 minute
/// duration, keyed by the event id so re-synthesis never reshuffles.
pub(super) fn meeting_local_times(event_id: &str) -> (String, String) {
    let seed = hash_seed(event_id);
    let start = 9 * 60 + 30 * (seed % 15) as i32;
    let duration = 30 * (1 + (seed / 11) % 4) as i32;
    let fmt = |minutes: i32| format!("{:02}:{:02}", minutes / 60, minutes % 60);
    (fmt(start), fmt(start + duration))
}

/// Content-bearing attachments over the final set: transactional
/// receipts carry a PDF named after the sending org (four vendors must
/// never share one anonymous receipt name), DSN bounces wrap the
/// returned original. OTP mail is skipped entirely — a passcode email
/// never carries an attachment.
pub(super) fn attach_receipts_and_bounces(world: &World, emails: &mut [Email]) {
    for email in emails.iter_mut() {
        let seed = hash_seed(&email.id);
        match email.class {
            EmailClass::Transactional if !email.flags.is_otp && seed.is_multiple_of(2) => {
                let month = email.date.format("%Y-%m");
                let sender_label = world
                    .cast
                    .organizations
                    .iter()
                    .find(|o| Some(&o.id) == email.sender.organization.as_ref())
                    .map(|o| o.domain.split('.').next().unwrap_or_default().to_string())
                    .unwrap_or_else(|| {
                        email
                            .sender
                            .address
                            .split('@')
                            .next()
                            .unwrap_or_default()
                            .split('.')
                            .next()
                            .unwrap_or_default()
                            .to_string()
                    });
                email.attachments.push(Attachment {
                    filename: format!("{sender_label}-receipt-{month}.pdf"),
                    mime: "application/pdf".to_string(),
                    size_kb: 40 + (seed % 180) as u32,
                    suspicious: false,
                });
            }
            EmailClass::Automated if email.sender.address.starts_with("mailer-daemon") => {
                email.attachments.push(Attachment {
                    filename: "undelivered-message.eml".to_string(),
                    mime: "message/rfc822".to_string(),
                    size_kb: 3 + (seed % 6) as u32,
                    suspicious: false,
                });
            }
            _ => {}
        }
    }
}

/// Replies run longer than originals (measured 117 vs 85 median words);
/// the multiplier scales the sampled original-length target. Persona
/// voice factors multiply on top, so the dial ships below the raw
/// 117/85 ratio to hold the measured reply/original median band.
const REPLY_LENGTH_MULTIPLIER: f64 = 1.45;
const LENGTH_CEILING: f64 = 700.0;
const LENGTH_FLOOR: f64 = 20.0;

/// Per-persona length factors (measured per-sender spread p90/p10 ≈
/// 7x); symmetric around ~1.05 so the corpus median stays put while
/// individual voices spread.
const VOICE_FACTOR_LADDER: [f64; 7] = [0.42, 0.62, 0.82, 1.05, 1.45, 1.85, 2.25];
/// Senders below this many personal emails carry no voice factor: with
/// one or two mails there is no "voice" to establish.
const VOICE_FACTOR_MIN_MAILS: usize = 3;

/// Persona informality quota weights: markers concentrate on a messy
/// minority instead of spreading uniformly (measured 6.6%-13.9% of
/// mail carries slang/typo markers, unevenly by sender).
const INFORMALITY_QUOTAS: [(&str, f64); 3] =
    [("messy", 0.20), ("occasional", 0.45), ("never", 0.35)];
/// Hash firing rates per informality class: messy personas carry
/// markers on ~25% of their mail, occasional on ~4%.
const MESSY_MARKER_INVERSE_RATE: u64 = 4;
const OCCASIONAL_MARKER_INVERSE_RATE: u64 = 25;

const FR_GREETING_FAMILIES: [&str; 1] = ["bonjour"];
const FR_SIGNOFF_FAMILIES: [&str; 2] = ["merci", "bien_a_vous"];

/// FR closers that fit BOTH registers: a tu-thread body closed with
/// 'Bien à vous' is a register violation the validator rejects, and
/// thread register is not knowable at allocation time, so the formal
/// closer never draws.
const FR_GREETING_WEIGHTS: [(&str, f64); 2] = [("bonjour", 0.75), ("none", 0.25)];
const FR_SIGNOFF_WEIGHTS: [(&str, f64); 2] = [("merci", 0.55), ("none", 0.45)];

const DEFAULT_SUBJECT_SHAPES: [(&str, f64); 4] = [
    ("empty", 0.02),
    ("le_2_words", 0.20),
    ("words_3_5", 0.48),
    ("words_6_plus", 0.30),
];

fn en_greeting_weights(style: &Style) -> Vec<(String, f64)> {
    if !style.greeting_weights.is_empty() {
        return style
            .greeting_weights
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
    }
    style
        .greeting_families
        .iter()
        .filter(|family| !FR_GREETING_FAMILIES.contains(&family.as_str()))
        .map(|family| (family.clone(), 1.0))
        .collect()
}

fn en_signoff_weights(style: &Style) -> Vec<(String, f64)> {
    if !style.signoff_weights.is_empty() {
        return style
            .signoff_weights
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
    }
    style
        .signoff_families
        .iter()
        .filter(|family| !FR_SIGNOFF_FAMILIES.contains(&family.as_str()))
        .map(|family| (family.clone(), 1.0))
        .collect()
}

fn subject_shape_weights(style: &Style) -> Vec<(String, f64)> {
    if !style.subject_shapes.is_empty() {
        return style
            .subject_shapes
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
    }
    DEFAULT_SUBJECT_SHAPES
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect()
}

/// The reply set of the corpus: within every multi-email thread, every
/// email except the earliest by date (thread order breaks date ties).
fn thread_reply_ids(threads: &[Thread], emails: &[Email]) -> HashSet<String> {
    let dates: HashMap<&str, chrono::DateTime<chrono::Utc>> =
        emails.iter().map(|e| (e.id.as_str(), e.date)).collect();
    let mut replies = HashSet::new();
    for thread in threads {
        if thread.emails.len() < 2 {
            continue;
        }
        let earliest = thread
            .emails
            .iter()
            .enumerate()
            .min_by_key(|(position, id)| match dates.get(id.as_str()) {
                Some(date) => (date.timestamp_millis(), *position),
                None => (i64::MAX, *position),
            })
            .map(|(_, id)| id.clone());
        if let Some(earliest) = earliest {
            replies.extend(thread.emails.iter().filter(|id| **id != earliest).cloned());
        }
    }
    replies
}

/// Length factor per sender: candidates (senders of three or more
/// personal emails) are ordered heaviest first — ties broken by the
/// stable hash of the person id — and draw factors alternating from
/// the ladder's low and high ends, so the heaviest senders carry the
/// extremes and the assigned spread spans at least the ladder's 4.4x.
/// No RNG anywhere: the same roster always draws the same factors.
fn persona_length_factors(emails: &[Email]) -> HashMap<String, f64> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for email in emails.iter().filter(|e| e.class == EmailClass::Personal) {
        if let Some(person) = email.sender.person.as_deref() {
            *counts.entry(person).or_default() += 1;
        }
    }
    let mut candidates: Vec<(&str, usize)> = counts
        .into_iter()
        .filter(|(_, count)| *count >= VOICE_FACTOR_MIN_MAILS)
        .collect();
    candidates.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then(hash_seed(a.0).cmp(&hash_seed(b.0)))
            .then(a.0.cmp(b.0))
    });
    let draw_order = [0usize, 6, 1, 5, 2, 4, 3];
    candidates
        .into_iter()
        .enumerate()
        .map(|(index, (person, _))| {
            (
                person.to_string(),
                VOICE_FACTOR_LADDER[draw_order[index % draw_order.len()]],
            )
        })
        .collect()
}

/// Informality class per persona. The quota is spread over MAIL
/// weight, not persona count: personas are consumed heaviest-first
/// and each takes the class whose share of assigned mail is furthest
/// below its quota, so every class's share of mail tracks its quota
/// share. A persona-count-only positional quota would land "messy" on
/// whichever slice of the cast order sends the most mail and blow the
/// email-level marker band. Deterministic: same world, same classes.
fn informality_classes(world: &World, emails: &[Email]) -> HashMap<String, String> {
    let person_persona: HashMap<&str, &str> = world
        .cast
        .people
        .iter()
        .filter_map(|person| {
            person
                .persona
                .as_deref()
                .map(|persona_id| (person.id.as_str(), persona_id))
        })
        .collect();
    let mut mails: HashMap<&str, usize> = HashMap::new();
    for email in emails.iter().filter(|e| e.class == EmailClass::Personal) {
        if let Some(persona) = email
            .sender
            .person
            .as_deref()
            .and_then(|person| person_persona.get(person).copied())
        {
            *mails.entry(persona).or_default() += 1;
        }
    }
    let mut personas: Vec<(&str, usize)> = mails.into_iter().collect();
    personas.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut assigned_mail = [0f64; INFORMALITY_QUOTAS.len()];
    let mut running = 0usize;
    let mut classes = HashMap::new();
    for (persona, persona_mails) in personas {
        let after = (running + persona_mails) as f64;
        let mut pick = 0usize;
        let mut best = f64::MIN;
        for (index, (_, weight)) in INFORMALITY_QUOTAS.iter().enumerate() {
            let deficit = weight * after - assigned_mail[index];
            if deficit > best {
                best = deficit;
                pick = index;
            }
        }
        assigned_mail[pick] += persona_mails as f64;
        classes.insert(persona.to_string(), INFORMALITY_QUOTAS[pick].0.to_string());
        running += persona_mails;
    }
    classes
}

/// FNV-1a with a final avalanche step: the raw hash's low bits
/// correlate across sequential ids, so small moduli drawn straight
/// from it fire at the wrong rates.
fn mixed_hash(text: &str) -> u64 {
    let mut h = hash_seed(text);
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51afd7ed558ccd);
    h ^= h >> 33;
    h
}

/// Typo budgets for one informality class's personal emails: the
/// firing quota is exact (lowest mixed hashes fire, mirroring the
/// stranger-voice quota draws) so the email-level marker share lands
/// on the class arithmetic instead of hash luck; whether a fired messy
/// email carries one or two markers stays a hash pick.
fn assign_typo_budgets(class: &str, indices: &[usize], emails: &mut [Email]) {
    let rate = match class {
        "messy" => 1.0 / MESSY_MARKER_INVERSE_RATE as f64,
        "occasional" => 1.0 / OCCASIONAL_MARKER_INVERSE_RATE as f64,
        _ => {
            for &index in indices {
                emails[index].style_slot.typo_budget = 0;
            }
            return;
        }
    };
    let fires = (indices.len() as f64 * rate).round() as usize;
    let mut ranked: Vec<(u64, usize)> = indices
        .iter()
        .map(|&index| (mixed_hash(&emails[index].id), index))
        .collect();
    ranked.sort_unstable();
    for (rank, (seed, index)) in ranked.into_iter().enumerate() {
        emails[index].style_slot.typo_budget = if rank < fires {
            if class == "messy" {
                1 + u32::try_from((seed >> 3) % 2).unwrap_or(0)
            } else {
                1
            }
        } else {
            0
        };
    }
}

/// The exact quota units of an allocation, arranged by seeded draw
/// instead of item blocks: a blocked arrangement hands the
/// earliest-minted emails whichever family sorts first, and mint order
/// correlates with who sends (cast mail mints late, one-off strangers
/// early), which silently splits the corpus into per-group voices.
/// Quotas stay exact — only the unit order changes, deterministically.
fn shuffled_allocation(items: &[(String, f64)], count: usize, salt: &str) -> Vec<String> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut remaining: HashMap<String, usize> = HashMap::new();
    for unit in crate::census::exact_allocation(items, count) {
        *remaining.entry(unit).or_default() += 1;
    }
    let mut out = Vec::with_capacity(count);
    for position in 0..count {
        let seed = hash_seed(&format!("{salt}:{position}"));
        let total: usize = remaining.values().sum();
        let mut pick = &items[0].0;
        if total > 0 {
            let mut ticket = (seed % total as u64) as usize;
            for (key, _) in items {
                let have = remaining.get(key).copied().unwrap_or(0);
                if ticket < have {
                    pick = key;
                    break;
                }
                ticket -= have;
            }
        }
        *remaining.get_mut(pick).unwrap() -= 1;
        out.push(pick.clone());
    }
    out
}

pub(super) fn apply_style_slots(world: &World, threads: &[Thread], emails: &mut [Email]) {
    let buckets: Vec<((u32, u32), f64)> = world
        .style
        .length_histogram
        .iter()
        .filter_map(|(k, v)| {
            let (lo, hi) = k.split_once('-')?;
            Some(((lo.parse().ok()?, hi.parse().ok()?), *v))
        })
        .collect();
    let formalities: Vec<(String, f64)> = world
        .style
        .formality
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let greet_weights = en_greeting_weights(&world.style);
    let sign_weights = en_signoff_weights(&world.style);
    let shape_weights = subject_shape_weights(&world.style);
    let personal: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| e.class == EmailClass::Personal)
        .map(|(i, _)| i)
        .collect();
    let replies = thread_reply_ids(threads, emails);
    let factors = persona_length_factors(emails);
    let informality = informality_classes(world, emails);
    let person_persona: HashMap<&str, &str> = world
        .cast
        .people
        .iter()
        .filter_map(|person| {
            person
                .persona
                .as_deref()
                .map(|persona_id| (person.id.as_str(), persona_id))
        })
        .collect();
    // Length buckets stay in exact_allocation's blocked order: mint
    // order runs one-off strangers before the recurring cast, so the
    // block split lands the short buckets on strangers and the long
    // tail on the cast — the per-sender length split the voice ladder
    // multiplies into the measured spread.
    let lengths = crate::census::exact_allocation(&buckets, personal.len());
    let forms = shuffled_allocation(&formalities, personal.len(), "formality");
    // Family quotas are exact per language, so the EN weights land
    // even when the FR share shifts the overall personal mix.
    let en_slots: Vec<usize> = personal
        .iter()
        .copied()
        .filter(|&i| emails[i].language == Language::En)
        .collect();
    let fr_slots: Vec<usize> = personal
        .iter()
        .copied()
        .filter(|&i| emails[i].language == Language::Fr)
        .collect();
    let greet_alloc = shuffled_allocation(&greet_weights, en_slots.len(), "en-greeting");
    let sign_alloc = shuffled_allocation(&sign_weights, en_slots.len(), "en-signoff");
    let fr_greet_weights: Vec<(String, f64)> = FR_GREETING_WEIGHTS
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    let fr_sign_weights: Vec<(String, f64)> = FR_SIGNOFF_WEIGHTS
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    let fr_greet_alloc = shuffled_allocation(&fr_greet_weights, fr_slots.len(), "fr-greeting");
    let fr_sign_alloc = shuffled_allocation(&fr_sign_weights, fr_slots.len(), "fr-signoff");
    // Subject shapes belong to original mail only: replies inherit
    // their thread's subject verbatim.
    let original_slots: Vec<usize> = personal
        .iter()
        .copied()
        .filter(|&i| !replies.contains(&emails[i].id))
        .collect();
    let shape_alloc = shuffled_allocation(&shape_weights, original_slots.len(), "subject-shape");
    let mut en_position = 0usize;
    let mut fr_position = 0usize;
    let mut shape_position = 0usize;
    let mut classes_by_email: Vec<&str> = Vec::with_capacity(personal.len());
    for (slot_index, &email_index) in personal.iter().enumerate() {
        let email = &mut emails[email_index];
        if let Some(&(lo, hi)) = lengths.get(slot_index) {
            // u64 before the midpoint divide: bucket edges parse from
            // YAML strings, so extreme values must not wrap u32.
            let mut target = ((u64::from(lo) + u64::from(hi)) / 2) as f64;
            if replies.contains(&email.id) {
                target = (target * REPLY_LENGTH_MULTIPLIER).min(LENGTH_CEILING);
            }
            if let Some(factor) = email
                .sender
                .person
                .as_deref()
                .and_then(|person| factors.get(person))
            {
                target = (target * factor).clamp(LENGTH_FLOOR, LENGTH_CEILING);
            }
            let mid = target.round() as u32;
            email.style_slot.length_words = (mid.saturating_sub(5), mid.saturating_add(5));
        }
        if let Some(form) = forms.get(slot_index).cloned() {
            email.style_slot.formality = form;
        }
        if email.language == Language::Fr {
            if let Some(greet) = fr_greet_alloc.get(fr_position).cloned() {
                email.style_slot.greeting_family = greet;
            }
            if let Some(sign) = fr_sign_alloc.get(fr_position).cloned() {
                email.style_slot.signoff_family = sign;
            }
            fr_position += 1;
        } else {
            if let Some(greet) = greet_alloc.get(en_position).cloned() {
                email.style_slot.greeting_family = greet;
            }
            if let Some(sign) = sign_alloc.get(en_position).cloned() {
                email.style_slot.signoff_family = sign;
            }
            en_position += 1;
        }
        if !replies.contains(&email.id) {
            if let Some(shape) = shape_alloc.get(shape_position).cloned() {
                email.style_slot.subject_shape = shape;
            }
            shape_position += 1;
        }
        let informality_class = email
            .sender
            .person
            .as_deref()
            .and_then(|person| person_persona.get(person).copied())
            .and_then(|persona_id| informality.get(persona_id))
            .map(String::as_str)
            .unwrap_or("never");
        classes_by_email.push(informality_class);
    }
    // An empty subject cannot land on a thread whose subject the world
    // pins (collision threads quote their pinned line verbatim), nor on
    // a thread with replies (every child would pin to a bare "Re:");
    // swap the empty shape onto a standalone unpinned original so the
    // shape share still lands.
    let pinned_threads: HashSet<&str> = threads
        .iter()
        .filter_map(|thread| thread.subject_pinned.as_deref().map(|_| thread.id.as_str()))
        .collect();
    let thread_len = |email_thread: &str| {
        threads
            .iter()
            .find(|thread| thread.id == email_thread)
            .map(|thread| thread.emails.len())
            .unwrap_or(1)
    };
    let empty_holder = personal.iter().copied().find(|&index| {
        !replies.contains(&emails[index].id) && emails[index].style_slot.subject_shape == "empty"
    });
    if let Some(holder) = empty_holder {
        let holder_ok = !pinned_threads.contains(emails[holder].thread.as_str())
            && thread_len(emails[holder].thread.as_str()) == 1;
        if !holder_ok {
            let swap_target = personal.iter().copied().find(|&index| {
                !replies.contains(&emails[index].id)
                    && emails[index].style_slot.subject_shape != "empty"
                    && !pinned_threads.contains(emails[index].thread.as_str())
                    && thread_len(emails[index].thread.as_str()) == 1
            });
            if let Some(target) = swap_target {
                emails[holder].style_slot.subject_shape =
                    emails[target].style_slot.subject_shape.clone();
                emails[target].style_slot.subject_shape = "empty".to_string();
            } else {
                // No standalone original can hold an empty subject this
                // corpus; demote rather than pin children to a bare "Re:".
                emails[holder].style_slot.subject_shape = "words_3_5".to_string();
            }
        }
    }
    let mut by_class: HashMap<&str, Vec<usize>> = HashMap::new();
    for (class, &email_index) in classes_by_email.iter().zip(personal.iter()) {
        by_class.entry(class).or_default().push(email_index);
    }
    for (class, indices) in by_class {
        assign_typo_budgets(class, &indices, emails);
    }
    spread_stranger_voices(world, emails, &greet_weights, &sign_weights);
}

/// One-off strangers each draw one (greeting, signoff) voice pair from
/// the corpus realism weight map via exact quotas, and the per-sender
/// hash decides which quota unit each stranger takes — strangers and
/// cast mail therefore carry the same greeting/sign-off mix. A re-draw
/// when the pair would equal the previous (date-ordered) stranger's
/// keeps consecutive strangers from sharing a voice, and the hash
/// picks have no stride, so the sequence never shows a period. One
/// pair per sender keeps a stranger's own mail voice-consistent. Only
/// membership is lint-checked (not family distributions), so this
/// cannot break the style targets; formality and length slots are
/// untouched.
fn spread_stranger_voices(
    world: &World,
    emails: &mut [Email],
    greetings: &[(String, f64)],
    signoffs: &[(String, f64)],
) {
    let greet_pool: Vec<&str> = greetings.iter().map(|(g, _)| g.as_str()).collect();
    let sign_pool: Vec<&str> = signoffs.iter().map(|(s, _)| s.as_str()).collect();
    if greet_pool.len() < 2 || sign_pool.len() < 2 {
        return;
    }
    let greet_quota: Vec<(&str, f64)> = greetings
        .iter()
        .map(|(g, weight)| (g.as_str(), *weight))
        .collect();
    let sign_quota: Vec<(&str, f64)> = signoffs
        .iter()
        .map(|(s, weight)| (s.as_str(), *weight))
        .collect();
    let is_stranger =
        |person_id: &str| {
            world.cast.people.iter().any(|p| {
                p.id == person_id && !p.trap && p.canonical.role.as_deref() == Some("oneoff")
            })
        };
    let mut first_mail: HashMap<String, chrono::DateTime<chrono::Utc>> = HashMap::new();
    for email in emails.iter() {
        if email.class != EmailClass::Personal || email.language == Language::Fr {
            continue;
        }
        if let Some(person_id) = &email.sender.person {
            if is_stranger(person_id) {
                first_mail
                    .entry(person_id.clone())
                    .and_modify(|date| *date = (*date).min(email.date))
                    .or_insert(email.date);
            }
        }
    }
    let mut strangers: Vec<(chrono::DateTime<chrono::Utc>, String)> = first_mail
        .into_iter()
        .map(|(id, date)| (date, id))
        .collect();
    strangers.sort();

    fn draw<'a>(pool: &[&'a str], remaining: &HashMap<&'a str, usize>, seed: u64) -> &'a str {
        let total: usize = pool
            .iter()
            .map(|item| remaining.get(*item).copied().unwrap_or(0))
            .sum();
        if total == 0 {
            return pool[(seed % pool.len() as u64) as usize];
        }
        let mut ticket = (seed % total as u64) as usize;
        for item in pool {
            let count = remaining.get(*item).copied().unwrap_or(0);
            if ticket < count {
                return item;
            }
            ticket -= count;
        }
        pool.last().copied().unwrap()
    }
    fn quota_left<'a>(weights: &[(&'a str, f64)], count: usize) -> HashMap<&'a str, usize> {
        let allocated = crate::census::exact_allocation(weights, count);
        weights
            .iter()
            .map(|&(item, _)| (item, allocated.iter().filter(|&&a| a == item).count()))
            .collect()
    }
    let mut greet_left = quota_left(&greet_quota, strangers.len());
    let mut sign_left = quota_left(&sign_quota, strangers.len());
    let mut previous: Option<(&str, &str)> = None;
    for person_id in strangers.iter().map(|(_, id)| id) {
        let mut greet = draw(
            &greet_pool,
            &greet_left,
            hash_seed(&format!("{person_id}-greet")),
        );
        let mut sign = draw(
            &sign_pool,
            &sign_left,
            hash_seed(&format!("{person_id}-sign")),
        );
        // No two date-consecutive strangers share a voice pair: when
        // the weighted draw lands on the previous stranger's pair,
        // re-draw the signoff a few times, then force a differing
        // greeting (the pools hold at least two families, so a
        // different pair always exists — even past the quota tail).
        if previous == Some((greet, sign)) {
            for attempt in 1..4 {
                sign = draw(
                    &sign_pool,
                    &sign_left,
                    hash_seed(&format!("{person_id}-sign-{attempt}")),
                );
                if previous.is_none_or(|(_, prev)| prev != sign) {
                    break;
                }
            }
            if previous == Some((greet, sign)) {
                greet = greet_pool
                    .iter()
                    .copied()
                    .find(|candidate| previous.is_none_or(|(prev, _)| prev != *candidate))
                    .unwrap_or(greet);
            }
        }
        let chosen = (greet, sign);
        if let Some(count) = greet_left.get_mut(chosen.0) {
            *count = count.saturating_sub(1);
        }
        if let Some(count) = sign_left.get_mut(chosen.1) {
            *count = count.saturating_sub(1);
        }
        previous = Some(chosen);
        for email in emails.iter_mut() {
            if email.class == EmailClass::Personal
                && email.language == Language::En
                && email.sender.person.as_deref() == Some(person_id.as_str())
            {
                email.style_slot.greeting_family = chosen.0.to_string();
                email.style_slot.signoff_family = chosen.1.to_string();
            }
        }
    }
}

/// Traps: designate host emails (unclaimed newsletters). Hosts
/// round-robin so traps spread across the noise mail instead of piling
/// onto the same two newsletters; when free newsletters run out, the
/// last hosts are shared.
pub(super) fn designate_trap_hosts(world: &mut World, emails: &mut [Email]) {
    // Hosts round-robin so traps spread across the noise mail instead
    // of piling onto the same two newsletters; when free newsletters
    // run out, the last hosts are shared.
    let matter_emails: HashSet<String> = world
        .matters
        .iter()
        .flat_map(|m| m.emails.iter().map(|me| me.email.clone()))
        .collect();
    let free_newsletters: Vec<String> = emails
        .iter()
        .filter(|e| e.class == EmailClass::Newsletter && !matter_emails.contains(&e.id))
        .map(|e| e.id.clone())
        .collect();
    let mut host_of: HashMap<String, Vec<String>> = HashMap::new();
    if !free_newsletters.is_empty() {
        for (index, person) in world.cast.people.iter_mut().filter(|p| p.trap).enumerate() {
            let host = free_newsletters[index.min(free_newsletters.len() - 1)].clone();
            person.appears_in = vec![host.clone()];
            host_of.entry(host).or_default().push(person.id.clone());
        }
    }
    for email in emails.iter_mut() {
        if let Some(trap_ids) = host_of.get(&email.id) {
            email.mentions.extend(trap_ids.iter().cloned());
        }
    }
}

/// Horizons: safe event refs (only past events) on personal mail. Each
/// email anchors to at most one event and each event anchors at most
/// EVENT_ATTACHMENT_CAP emails corpus-wide — with few roster events the
/// uncapped pass concentrated one dated fact across a third of all
/// personal mail, and the fill layer must render a referenced event's
/// date, so the same date kept resurfacing. Earliest-dated emails win
/// the anchors (deterministic order); the pick rotates into the
/// date-eligible event list from the email's own seed so attachments
/// spread across events instead of piling onto the latest one.
/// Emails past the cap carry no dated fact — plain personal prose.
pub(super) fn apply_event_horizons(world: &World, emails: &mut [Email]) {
    const EVENT_ATTACHMENT_CAP: usize = 2;
    let mut attached: HashMap<String, usize> = HashMap::new();
    let mut eligible: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| e.class == EmailClass::Personal && e.event_refs.is_empty())
        .map(|(index, _)| index)
        .collect();
    eligible.sort_by_key(|&index| (emails[index].date, emails[index].id.clone()));
    for index in eligible {
        let candidates: Vec<&Event> = world
            .timeline
            .events
            .iter()
            .filter(|ev| ev.date <= emails[index].date.date_naive())
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let start = (hash_seed(&emails[index].id) % candidates.len() as u64) as usize;
        let pick = (0..candidates.len())
            .map(|offset| (start + offset) % candidates.len())
            .find(|&ci| {
                attached
                    .get(&candidates[ci].id)
                    .is_none_or(|count| *count < EVENT_ATTACHMENT_CAP)
            });
        if let Some(ci) = pick {
            let event_id = candidates[ci].id.clone();
            emails[index].event_refs.push(event_id.clone());
            *attached.entry(event_id).or_default() += 1;
        }
    }
}

#[cfg(test)]
mod style_tests {
    use super::*;
    use chrono::TimeZone;
    use std::collections::BTreeMap;

    fn empty_test_world() -> World {
        let start = chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        let end = chrono::NaiveDate::from_ymd_opt(2025, 6, 30).unwrap();
        super::super::empty_world("style-slots-test", 7, &start, &end)
    }

    fn person(id: &str) -> Person {
        Person {
            id: id.to_string(),
            canonical: Canonical {
                name: id.to_string(),
                organization: None,
                role: None,
            },
            addresses: Vec::new(),
            aliases: Vec::new(),
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
            zone: None,
        }
    }

    fn email(id: &str, thread: &str, day: u32, sender: &str, language: Language) -> Email {
        Email {
            id: id.to_string(),
            thread: thread.to_string(),
            date: chrono::Utc.with_ymd_and_hms(2025, 3, day, 9, 0, 0).unwrap(),
            class: EmailClass::Personal,
            flags: Flags::default(),
            sender: Participant {
                person: Some(sender.to_string()),
                organization: None,
                alias: sender.to_string(),
                address: format!("{sender}@x.example"),
            },
            to: Vec::new(),
            language,
            style_slot: super::super::default_slot(),
            event_refs: Vec::new(),
            value_refs: Vec::new(),
            mentions: Vec::new(),
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
            evidence: None,
            dsn: None,
            notes: None,
        }
    }

    fn singleton_thread(id: &str, email_id: &str) -> Thread {
        Thread {
            id: id.to_string(),
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![email_id.to_string()],
            structure: None,
        }
    }

    fn families<'a>(emails: &[&'a Email], pick: fn(&Email) -> &str) -> BTreeMap<String, usize> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for email in emails {
            *counts.entry(pick(email).to_string()).or_default() += 1;
        }
        counts
    }

    fn quota_counts(weights: &[(String, f64)], count: usize) -> BTreeMap<String, usize> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for family in crate::census::exact_allocation(weights, count) {
            *counts.entry(family).or_default() += 1;
        }
        counts
    }

    fn run(world: &World, threads: &[Thread], emails: &mut [Email]) {
        apply_style_slots(world, threads, emails);
    }

    #[test]
    fn en_family_allocations_hit_the_weight_quotas_exactly() {
        let world = empty_test_world();
        let mut emails = Vec::new();
        let mut threads = Vec::new();
        for index in 0..20 {
            let id = format!("E{index:02}");
            emails.push(email(
                &id,
                &format!("T{index:02}"),
                1 + index,
                "P01",
                Language::En,
            ));
            threads.push(singleton_thread(&format!("T{index:02}"), &id));
        }
        for index in 20..30 {
            let id = format!("E{index:02}");
            emails.push(email(
                &id,
                &format!("T{index:02}"),
                1 + index,
                "P02",
                Language::Fr,
            ));
            threads.push(singleton_thread(&format!("T{index:02}"), &id));
        }
        let en_count = emails.iter().filter(|e| e.language == Language::En).count();
        let fr_count = emails.iter().filter(|e| e.language == Language::Fr).count();
        run(&world, &threads, &mut emails);
        let en_borrowed: Vec<&Email> = emails
            .iter()
            .filter(|e| e.language == Language::En)
            .collect();
        assert_eq!(en_borrowed.len(), en_count);
        assert_eq!(
            families(&en_borrowed, |e| &e.style_slot.greeting_family),
            quota_counts(&en_greeting_weights(&world.style), en_count)
        );
        assert_eq!(
            families(&en_borrowed, |e| &e.style_slot.signoff_family),
            quota_counts(&en_signoff_weights(&world.style), en_count)
        );
        let fr_borrowed: Vec<&Email> = emails
            .iter()
            .filter(|e| e.language == Language::Fr)
            .collect();
        let fr_greet: Vec<(String, f64)> = FR_GREETING_WEIGHTS
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect();
        let fr_sign: Vec<(String, f64)> = FR_SIGNOFF_WEIGHTS
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect();
        assert_eq!(fr_borrowed.len(), fr_count);
        assert_eq!(
            families(&fr_borrowed, |e| &e.style_slot.greeting_family),
            quota_counts(&fr_greet, fr_count)
        );
        assert_eq!(
            families(&fr_borrowed, |e| &e.style_slot.signoff_family),
            quota_counts(&fr_sign, fr_count)
        );
    }

    #[test]
    fn reply_multiplier_scales_non_earliest_thread_mail() {
        let mut world = empty_test_world();
        world.style.length_histogram = [("100-200".to_string(), 1.0)].into_iter().collect();
        // Thread lists the later email first: earliest is decided by
        // date, not list position.
        let thread = Thread {
            id: "T1".to_string(),
            kind: ThreadKind::Chain,
            subject_pinned: None,
            collides_with: None,
            emails: vec!["E-late".to_string(), "E-early".to_string()],
            structure: None,
        };
        let mut emails = vec![
            email("E-late", "T1", 10, "P01", Language::En),
            email("E-early", "T1", 2, "P02", Language::En),
        ];
        run(&world, std::slice::from_ref(&thread), &mut emails);
        assert_eq!(emails[1].style_slot.length_words, (145, 155));
        assert_eq!(emails[0].style_slot.length_words, (213, 223));

        // The multiplier clamps at the histogram ceiling.
        world.style.length_histogram = [("660-700".to_string(), 1.0)].into_iter().collect();
        let mut emails = vec![
            email("E-early", "T1", 2, "P01", Language::En),
            email("E-late", "T1", 10, "P02", Language::En),
        ];
        run(&world, std::slice::from_ref(&thread), &mut emails);
        assert_eq!(emails[0].style_slot.length_words, (675, 685));
        assert_eq!(emails[1].style_slot.length_words, (695, 705));
    }

    #[test]
    fn persona_factors_give_heavy_senders_the_extremes() {
        let mut world = empty_test_world();
        world.style.length_histogram = [("100-200".to_string(), 1.0)].into_iter().collect();
        let mut emails = Vec::new();
        let mut threads = Vec::new();
        let sends = [("P01", 6), ("P02", 5), ("P03", 4), ("P04", 1)];
        let mut counter = 0;
        for (sender, count) in sends {
            for _ in 0..count {
                let id = format!("E{counter:02}");
                counter += 1;
                emails.push(email(&id, &format!("T{id}"), 1, sender, Language::En));
                threads.push(singleton_thread(&format!("T{id}"), &id));
            }
        }
        let mut first = emails.clone();
        run(&world, &threads, &mut first);
        let mid = |emails: &[Email], sender: &str| {
            let slot = &emails
                .iter()
                .find(|e| e.sender.person.as_deref() == Some(sender))
                .unwrap()
                .style_slot;
            (u64::from(slot.length_words.0) + u64::from(slot.length_words.1)) / 2
        };
        // Heaviest sender draws the ladder floor, second-heaviest the
        // ceiling: 150 * 0.42 vs 150 * 2.25.
        assert_eq!(mid(&first, "P01"), 63);
        assert_eq!(mid(&first, "P02"), 338);
        let spread = mid(&first, "P02") as f64 / mid(&first, "P01") as f64;
        assert!(spread >= 4.0, "assigned spread {spread} must reach 4x");
        // Below the three-mail floor a sender carries no factor.
        assert_eq!(mid(&first, "P04"), 150);
        // Deterministic: the same inputs draw the same factors.
        let mut second = emails.clone();
        run(&world, &threads, &mut second);
        assert_eq!(mid(&second, "P01"), 63);
        assert_eq!(mid(&second, "P02"), 338);
    }

    #[test]
    fn typo_quota_lands_in_band_on_a_skewed_cast() {
        // One heavy 10-mail persona plus 1-2-mail personas: the cast
        // shape that broke the persona-count-only quota.
        let mail_counts: [usize; 10] = [10, 2, 2, 2, 1, 1, 1, 1, 1, 1];
        let mut world = empty_test_world();
        world.style.length_histogram = [("100-200".to_string(), 1.0)].into_iter().collect();
        let mut emails = Vec::new();
        let mut threads = Vec::new();
        let mut counter = 0;
        for (index, count) in mail_counts.iter().enumerate() {
            let person_id = format!("P{index:02}");
            let persona_id = format!("PER{index:02}");
            world.cast.people.push(Person {
                persona: Some(persona_id.clone()),
                ..person(&person_id)
            });
            world.personas.push(Persona {
                id: persona_id,
                facts: Vec::new(),
                relationships: Vec::new(),
                writing_samples: Vec::new(),
            });
            for _ in 0..*count {
                let id = format!("E{counter:03}");
                counter += 1;
                emails.push(email(&id, &format!("T{id}"), 1, &person_id, Language::En));
                threads.push(singleton_thread(&format!("T{id}"), &id));
            }
        }
        assert_eq!(
            informality_classes(&world, &emails),
            informality_classes(&world, &emails),
            "class assignment is deterministic"
        );
        run(&world, &threads, &mut emails);
        let classes = informality_classes(&world, &emails);
        let class_of_person = |person_id: &str| -> String {
            let persona_id = world
                .cast
                .people
                .iter()
                .find(|p| p.id == person_id)
                .and_then(|p| p.persona.clone())
                .unwrap();
            classes[&persona_id].clone()
        };
        let never = classes.values().filter(|c| c.as_str() == "never").count();
        assert!(
            never as f64 / classes.len() as f64 >= 0.30,
            "{never}/{} personas at never",
            classes.len()
        );
        let mut expected_carriers = 0.0f64;
        let mut class_emails: HashMap<&str, usize> = HashMap::new();
        let mut class_carriers: HashMap<&str, usize> = HashMap::new();
        for email in &emails {
            let class = class_of_person(email.sender.person.as_deref().unwrap());
            let budget = email.style_slot.typo_budget;
            let class_key = match class.as_str() {
                "messy" => "messy",
                "occasional" => "occasional",
                _ => "never",
            };
            match class_key {
                "never" => assert_eq!(budget, 0, "{}: never senders carry no budget", email.id),
                "occasional" => assert!(budget <= 1),
                "messy" => assert!(budget <= 2),
                other => panic!("unknown informality class {other}"),
            }
            let rate = match class_key {
                "messy" => 1.0 / MESSY_MARKER_INVERSE_RATE as f64,
                "occasional" => 1.0 / OCCASIONAL_MARKER_INVERSE_RATE as f64,
                _ => 0.0,
            };
            expected_carriers += rate;
            *class_emails.entry(class_key).or_default() += 1;
            if budget >= 1 {
                *class_carriers.entry(class_key).or_default() += 1;
            }
        }
        let expected_share = expected_carriers / emails.len() as f64;
        assert!(
            (0.05..=0.07).contains(&expected_share),
            "mail-weighted carrier share {expected_share} outside 0.05-0.07"
        );
        for (class, count) in &class_emails {
            let rate = match *class {
                "messy" => 1.0 / MESSY_MARKER_INVERSE_RATE as f64,
                "occasional" => 1.0 / OCCASIONAL_MARKER_INVERSE_RATE as f64,
                _ => 0.0,
            };
            let fires = (*count as f64 * rate).round() as usize;
            assert_eq!(
                class_carriers.get(class).copied().unwrap_or(0),
                fires,
                "{class} fires exactly its quota ({fires} of {count})"
            );
        }
    }

    #[test]
    fn subject_shapes_skip_replies_and_hit_the_quotas() {
        let world = empty_test_world();
        let mut emails = Vec::new();
        let mut threads = Vec::new();
        for index in 0..10 {
            let id = format!("E{index:02}");
            emails.push(email(
                &id,
                &format!("T{index:02}"),
                1 + index,
                "P01",
                Language::En,
            ));
            threads.push(singleton_thread(&format!("T{index:02}"), &id));
        }
        emails.push(email("F01", "TF1", 20, "P01", Language::Fr));
        threads.push(singleton_thread("TF1", "F01"));
        emails.push(email("F02", "TF2", 21, "P01", Language::Fr));
        threads.push(singleton_thread("TF2", "F02"));
        let chain = Thread {
            id: "TC".to_string(),
            kind: ThreadKind::Chain,
            subject_pinned: None,
            collides_with: None,
            emails: vec!["C-root".to_string(), "C-reply".to_string()],
            structure: None,
        };
        emails.push(email("C-root", "TC", 1, "P01", Language::En));
        emails.push(email("C-reply", "TC", 5, "P01", Language::En));
        threads.push(chain);
        run(&world, &threads, &mut emails);
        let originals: Vec<&Email> = emails.iter().filter(|e| e.id != "C-reply").collect();
        assert_eq!(originals.len(), 13);
        assert_eq!(
            families(&originals, |e| &e.style_slot.subject_shape),
            quota_counts(&subject_shape_weights(&world.style), originals.len())
        );
        let reply = emails.iter().find(|e| e.id == "C-reply").unwrap();
        assert_eq!(reply.style_slot.subject_shape, "words_3_5");
    }
}

#[cfg(test)]
mod evidence_tests {
    use super::*;
    use crate::schema::{
        Evidence, EvidenceProfile, Lookup, LookupStep, Query, TieBreak, TieBreakRule,
    };
    use chrono::TimeZone;

    /// The dial knobs mirror docs/style-guide-realism.md §2; this pin
    /// fails when one side drifts without the other.
    #[test]
    fn dial_knobs_match_the_style_guide() {
        assert_eq!(LOOSE_MEMBER_RATE, 0.65);
        assert_eq!(NEARLY_MUTE_MEMBER_RATE, 0.15);
        assert_eq!(REPLY_LENGTH_MULTIPLIER, 1.45);
    }

    /// Name briefs render the vocabulary shapes with the matter's
    /// short reference form — the surface the evidence gate accepts.
    #[test]
    fn name_briefs_render_the_short_reference_form() {
        let mut slots = Vec::new();
        let email = member_email("E900", "T900", 5, &mut slots, "note");
        let matter = matter(
            "M90",
            "Halcyon rebrand",
            "Refreshing the seasonal menu collateral.",
            &["E900"],
        );
        brief_name_form(&email, &mut slots, &matter);
        let context = slots.last().unwrap().2.clone();
        assert!(
            context.contains("Halcyon") && !context.contains("Halcyon rebrand"),
            "the brief quotes the short form: {context}"
        );
    }

    fn empty_dial_world() -> World {
        let start = chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        let end = chrono::NaiveDate::from_ymd_opt(2025, 6, 30).unwrap();
        super::super::empty_world("evidence-dial-test", 11, &start, &end)
    }

    fn member_email(
        id: &str,
        thread: &str,
        day: u32,
        slots: &mut Vec<(String, String, String)>,
        note_context: &str,
    ) -> Email {
        Email {
            notes: Some(super::super::filler::slot(slots, "note", note_context)),
            ..super::super::base_email(
                id,
                thread,
                chrono::Utc.with_ymd_and_hms(2025, 3, day, 9, 0, 0).unwrap(),
                EmailClass::Personal,
                Participant {
                    person: Some("P01".to_string()),
                    organization: None,
                    alias: "sender".to_string(),
                    address: "sender@x.example".to_string(),
                },
                Vec::new(),
                None,
            )
        }
    }

    fn matter(id: &str, name: &str, summary: &str, members: &[&str]) -> Matter {
        Matter {
            id: id.to_string(),
            name: name.to_string(),
            summary: summary.to_string(),
            emails: members
                .iter()
                .map(|email| MatterEmail {
                    email: (*email).to_string(),
                    primary: false,
                })
                .collect(),
            threads: Vec::new(),
            evidence_profile: None,
        }
    }

    fn strict_query(matter_id: &str, threads: bool) -> Query {
        let source = if threads {
            LookupStep::ThreadsOfMatter {
                matter: matter_id.to_string(),
            }
        } else {
            LookupStep::EmailsOfMatter {
                matter: matter_id.to_string(),
            }
        };
        Query {
            id: format!("Q-{matter_id}"),
            question: String::new(),
            lookup: Lookup {
                steps: vec![source, LookupStep::Count],
            },
            tie_break: TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
            answer_shape: None,
            expected_refusal: false,
            difficulty: None,
            drawer: false,
        }
    }

    #[test]
    fn profile_quota_lands_in_band_and_forces_strict_matters() {
        let mut world = empty_dial_world();
        let mut slots = Vec::new();
        for index in 1..=61 {
            let email_id = format!("E{index:03}");
            let thread_id = format!("T{index:03}");
            world.emails.push(member_email(
                &email_id,
                &thread_id,
                1 + (index % 27) as u32,
                &mut slots,
                &format!("note {index}"),
            ));
            world.matters.push(matter(
                &format!("M{index:02}"),
                &format!("Work {index}"),
                &format!("Summary {index} for the studio."),
                &[&email_id],
            ));
        }
        world.queries = vec![strict_query("M01", false), strict_query("M02", true)];
        apply_evidence_dial(&mut world, &mut slots);
        let count = |profile: EvidenceProfile| {
            world
                .matters
                .iter()
                .filter(|m| m.evidence_profile == Some(profile))
                .count()
        };
        assert_eq!(count(EvidenceProfile::FullyEvidenced), 17);
        assert_eq!(count(EvidenceProfile::Loose), 32);
        assert_eq!(count(EvidenceProfile::NearlyMute), 12);
        let total = world.matters.len() as f64;
        let fully = count(EvidenceProfile::FullyEvidenced) as f64 / total;
        let loose = count(EvidenceProfile::Loose) as f64 / total;
        let mute = count(EvidenceProfile::NearlyMute) as f64 / total;
        assert!((0.20..=0.30).contains(&fully), "{fully}");
        assert!((0.50..=0.65).contains(&loose), "{loose}");
        assert!((0.10..=0.20).contains(&mute), "{mute}");
        for matter in &world.matters {
            let expected = if matter.id == "M01" || matter.id == "M02" {
                EvidenceProfile::FullyEvidenced
            } else {
                matter.evidence_profile.unwrap()
            };
            assert_eq!(matter.evidence_profile, Some(expected), "{}", matter.id);
        }
        // Deterministic: the same world draws the same profiles.
        let first: Vec<Option<EvidenceProfile>> =
            world.matters.iter().map(|m| m.evidence_profile).collect();
        let mut rerun = empty_dial_world();
        let mut rerun_slots = Vec::new();
        for index in 1..=61 {
            let email_id = format!("E{index:03}");
            let thread_id = format!("T{index:03}");
            rerun.emails.push(member_email(
                &email_id,
                &thread_id,
                1 + (index % 27) as u32,
                &mut rerun_slots,
                &format!("note {index}"),
            ));
            rerun.matters.push(matter(
                &format!("M{index:02}"),
                &format!("Work {index}"),
                &format!("Summary {index} for the studio."),
                &[&email_id],
            ));
        }
        rerun.queries = vec![strict_query("M01", false), strict_query("M02", true)];
        apply_evidence_dial(&mut rerun, &mut rerun_slots);
        let second: Vec<Option<EvidenceProfile>> =
            rerun.matters.iter().map(|m| m.evidence_profile).collect();
        assert_eq!(first, second);
    }

    #[test]
    fn member_dial_hits_each_profile_rate() {
        let mut world = empty_dial_world();
        let mut slots = Vec::new();
        let profiles = [
            ("M01", EvidenceProfile::FullyEvidenced),
            ("M02", EvidenceProfile::Loose),
            ("M03", EvidenceProfile::NearlyMute),
        ];
        let mut member_index = 0usize;
        for (matter_id, profile) in profiles {
            let mut members: Vec<&str> = Vec::new();
            for _ in 0..10 {
                member_index += 1;
                let email_id = format!("E{member_index:03}");
                let thread_id = format!("T{member_index:03}");
                world
                    .emails
                    .push(member_email(&email_id, &thread_id, 1, &mut slots, "note"));
                members.push(leak_str(&email_id));
            }
            let mut row = matter(matter_id, "Work", "Summary for the studio.", &members);
            row.evidence_profile = Some(profile);
            world.matters.push(row);
        }
        let index_of: HashMap<String, usize> = world
            .emails
            .iter()
            .enumerate()
            .map(|(index, email)| (email.id.clone(), index))
            .collect();
        let mut owned = std::mem::take(&mut world.emails);
        for matter in &world.matters {
            dial_matter_members(matter, &index_of, &mut owned, &mut slots);
        }
        world.emails = owned;
        for (matter_id, expected_rate) in [("M01", 1.0f64), ("M02", 0.7f64), ("M03", 0.2f64)] {
            let matter = world.matters.iter().find(|m| m.id == matter_id).unwrap();
            let evidenced = matter
                .emails
                .iter()
                .filter(|link| {
                    world
                        .emails
                        .iter()
                        .find(|e| e.id == link.email)
                        .unwrap()
                        .evidence
                        .is_some()
                })
                .count();
            assert_eq!(evidenced as f64 / 10.0, expected_rate, "{matter_id}");
        }
        let loose_rate = {
            let matter = world.matters.iter().find(|m| m.id == "M02").unwrap();
            let evidenced = matter
                .emails
                .iter()
                .filter(|link| {
                    world
                        .emails
                        .iter()
                        .find(|e| e.id == link.email)
                        .unwrap()
                        .evidence
                        .is_some()
                })
                .count();
            evidenced as f64 / 10.0
        };
        assert!((0.65..=0.80).contains(&loose_rate));
    }

    fn leak_str(text: &str) -> &'static str {
        Box::leak(text.to_string().into_boxed_str())
    }

    #[test]
    fn form_quota_and_all_three_forms_on_a_big_fully_matter() {
        let mut world = empty_dial_world();
        let mut slots = Vec::new();
        // 12 members over six 2-email threads: every member shares a
        // thread, so chain candidates are unconstrained.
        let mut members: Vec<&str> = Vec::new();
        for index in 0..12 {
            let email_id = format!("E{index:03}");
            let pair_thread = (index / 2) + 1;
            let thread_id = format!("T{pair_thread:03}");
            world.emails.push(member_email(
                &email_id,
                &thread_id,
                1 + (index % 27) as u32,
                &mut slots,
                "note",
            ));
            members.push(leak_str(&email_id));
        }
        world.matters.push(matter(
            "M01",
            "Halcyon rebrand",
            "Refreshing the seasonal menu collateral and window signage for the café.",
            &members,
        ));
        world.queries = vec![strict_query("M01", false)];
        apply_evidence_dial(&mut world, &mut slots);
        let matter = &world.matters[0];
        assert_eq!(
            matter.evidence_profile,
            Some(EvidenceProfile::FullyEvidenced)
        );
        let evidence_of = |id: &str| {
            world
                .emails
                .iter()
                .find(|e| e.id == id)
                .unwrap()
                .evidence
                .unwrap()
        };
        let mut counts = [0usize; 3];
        for link in &matter.emails {
            counts[evidence_slot(evidence_of(&link.email))] += 1;
        }
        assert_eq!(counts, [5, 4, 3], "name/chain/content over 12 members");
        // Every chain member shares its thread with a name/content
        // member of the same matter.
        for link in &matter.emails {
            if evidence_of(&link.email) != Evidence::Chain {
                continue;
            }
            let thread = &world
                .emails
                .iter()
                .find(|e| e.id == link.email)
                .unwrap()
                .thread;
            assert!(
                matter.emails.iter().any(|other| {
                    other.email != link.email
                        && evidence_of(&other.email) != Evidence::Chain
                        && world
                            .emails
                            .iter()
                            .find(|e| e.id == other.email)
                            .unwrap()
                            .thread
                            == *thread
                }),
                "chain member {} has a name/content mate",
                link.email
            );
        }
    }

    #[test]
    fn chains_need_thread_mates_and_singleton_matters_carry_none() {
        let mut world = empty_dial_world();
        let mut slots = Vec::new();
        // M01: five members on singleton threads — chains impossible.
        // M02: four singletons plus one sharing pair — chains only on
        // the pair, capped at one.
        let mut m01: Vec<&str> = Vec::new();
        for index in 0..5 {
            let email_id = format!("E{index:03}");
            world.emails.push(member_email(
                &email_id,
                &format!("T{index:03}"),
                1,
                &mut slots,
                "note",
            ));
            m01.push(leak_str(&email_id));
        }
        let mut m02: Vec<&str> = Vec::new();
        for index in 5..11 {
            let thread = if index < 9 {
                format!("T{index:03}")
            } else {
                "T-pair".to_string()
            };
            let email_id = format!("E{index:03}");
            world
                .emails
                .push(member_email(&email_id, &thread, 2, &mut slots, "note"));
            m02.push(leak_str(&email_id));
        }
        world.matters.push(matter(
            "M01",
            "Alpha work",
            "Alpha summary for the studio.",
            &m01,
        ));
        world.matters.push(matter(
            "M02",
            "Beta work",
            "Beta summary for the studio.",
            &m02,
        ));
        world.queries = vec![strict_query("M01", false), strict_query("M02", true)];
        apply_evidence_dial(&mut world, &mut slots);
        let evidence_of =
            |world: &World, id: &str| world.emails.iter().find(|e| e.id == id).unwrap().evidence;
        for matter in &world.matters {
            let chains = matter
                .emails
                .iter()
                .filter(|link| evidence_of(&world, &link.email) == Some(Evidence::Chain))
                .count();
            if matter.id == "M01" {
                assert_eq!(chains, 0, "no thread mates, no chains");
            } else {
                assert_eq!(chains, 1, "only the pair can chain, capped at one");
                for link in &matter.emails {
                    if evidence_of(&world, &link.email) == Some(Evidence::Chain) {
                        let thread = &world
                            .emails
                            .iter()
                            .find(|e| e.id == link.email)
                            .unwrap()
                            .thread;
                        assert!(
                            matter.emails.iter().any(|other| {
                                other.email != link.email
                                    && evidence_of(&world, &other.email)
                                        .is_some_and(|evidence| evidence != Evidence::Chain)
                                    && world
                                        .emails
                                        .iter()
                                        .find(|e| e.id == other.email)
                                        .unwrap()
                                        .thread
                                        == *thread
                            }),
                            "chain has a name/content mate in its thread"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn briefings_follow_the_assigned_forms() {
        let mut world = empty_dial_world();
        let mut slots = Vec::new();
        // One matter (a single matter draws the loose profile), four
        // members: one names the matter already (Name-forced), the dial
        // evidences two more, one stays bare and gets the anchor-free
        // directive.
        let mut members: Vec<&str> = Vec::new();
        for index in 0..4 {
            let email_id = format!("E{index:03}");
            let context = if index == 0 {
                "a note that names the Fondation Rivière annual report already"
            } else {
                "a plain note"
            };
            world.emails.push(member_email(
                &email_id,
                &format!("T{index:03}"),
                1,
                &mut slots,
                context,
            ));
            members.push(leak_str(&email_id));
        }
        world.matters.push(matter(
            "M01",
            "Fondation Rivière annual report",
            "Annual report layout and river cleanup campaign visuals pending sign-off.",
            &members,
        ));
        apply_evidence_dial(&mut world, &mut slots);
        assert_eq!(
            world.matters[0].evidence_profile,
            Some(EvidenceProfile::Loose)
        );
        let mut seen = [false; 3];
        for link in &world.matters[0].emails {
            let email = world.emails.iter().find(|e| e.id == link.email).unwrap();
            let context = note_context(&slots, &email.notes).unwrap();
            match email.evidence {
                Some(Evidence::Name) => {
                    seen[0] = true;
                    assert!(
                        context.contains("using a phrase like")
                            && context.contains("Fondation Rivière annual report"),
                        "name briefing names the matter: {context}"
                    );
                }
                Some(Evidence::Content) => {
                    seen[2] = true;
                    assert!(
                        context.contains("by its substance only")
                            && context.contains("the Annual report layout work")
                            && context.contains("do NOT use its name"),
                        "content briefing carries the phrase: {context}"
                    );
                }
                Some(Evidence::Chain) => {
                    seen[1] = true;
                    assert!(
                        context.contains("through the thread"),
                        "chain briefing: {context}"
                    );
                }
                None => assert!(
                    context.contains("never names the ongoing work"),
                    "un-evidenced briefing: {context}"
                ),
            }
        }
        assert_eq!(
            seen,
            [true, false, true],
            "name forced, two content, one bare"
        );
    }
}
