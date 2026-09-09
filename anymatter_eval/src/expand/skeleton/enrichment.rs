use super::super::{OrgHint, PersonHint, Roster};
use super::cast::pid;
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
/// names the client org), and the content-first notes thread the
/// matter name into the prose — so every email linked to such a
/// matter will name that entity. The mention must therefore exist in
/// the manifest ground truth, and designation lifts the cast-leakage
/// ban the note's own matter reference would otherwise trip. Only
/// unambiguous surfaces mint: forms claimed by several entities
/// (collision twins, cross-kind homonyms) and traps are skipped —
/// never guess. Skeleton surface forms are fill tokens, so the scan
/// matches roster names (the strings the fill pins verbatim) against
/// the literal matter names, participants and existing mentions are
/// never duplicated, and new ids append sorted for determinism.
pub(super) fn complete_matter_mentions(
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    org_ids: &HashMap<String, String>,
    world: &World,
    emails: &mut [Email],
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
    let trap_ids: HashSet<&str> = world
        .cast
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
        for matter in &world.matters {
            let linked = matter.threads.iter().any(|t| t == &email.thread)
                || matter.emails.iter().any(|link| link.email == email.id);
            if !linked {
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
                "the formal titled form of {} for official correspondence: their exact name prefixed with one professional title such as \"Me \", \"Dr \", or \"Mme \"",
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
/// from the fill call.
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
        });
        email.event_refs.push(event_id.clone());
        let claim = if email.method == Some(CalendarMethod::Cancel) {
            format!(
                "this cancellation calls off the meeting that was scheduled for {date} (timeline event {event_id})"
            )
        } else {
            format!("this invitation schedules a meeting on {date} (timeline event {event_id})")
        };
        extend_note(email, slots, &claim);
    }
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

pub(super) fn apply_style_slots(world: &mut World, emails: &mut [Email]) {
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
    let greetings: Vec<(String, f64)> = world
        .style
        .greeting_families
        .iter()
        .filter(|g| **g != "bonjour")
        .map(|g| (g.clone(), 1.0))
        .collect();
    let signoffs: Vec<(String, f64)> = world
        .style
        .signoff_families
        .iter()
        .filter(|s| **s != "merci" && **s != "bien_a_vous")
        .map(|s| (s.clone(), 1.0))
        .collect();
    let personal: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| e.class == EmailClass::Personal)
        .map(|(i, _)| i)
        .collect();
    let lengths = crate::census::exact_allocation(&buckets, personal.len());
    let forms = crate::census::exact_allocation(&formalities, personal.len());
    let greet_alloc = crate::census::exact_allocation(&greetings, personal.len());
    let sign_alloc = crate::census::exact_allocation(&signoffs, personal.len());
    for (slot_index, email_index) in personal.iter().enumerate() {
        let email = &mut emails[*email_index];
        if let Some(&(lo, hi)) = lengths.get(slot_index) {
            // u64 before the midpoint divide: bucket edges parse from
            // YAML strings, so extreme values must not wrap u32.
            let mid = ((u64::from(lo) + u64::from(hi)) / 2) as u32;
            email.style_slot.length_words = (mid.saturating_sub(5), mid.saturating_add(5));
        }
        if let Some(form) = forms.get(slot_index).cloned() {
            email.style_slot.formality = form;
        }
        // French mail takes the French families; the rest split over
        // the remaining greeting/signoff families so the corpus never
        // hardens into one voice.
        if email.language == Language::Fr {
            email.style_slot.greeting_family = "bonjour".to_string();
            email.style_slot.signoff_family = if slot_index % 2 == 0 {
                "merci".to_string()
            } else {
                "bien_a_vous".to_string()
            };
        } else {
            if let Some(greet) = greet_alloc.get(slot_index).cloned() {
                email.style_slot.greeting_family = greet;
            }
            if let Some(sign) = sign_alloc.get(slot_index).cloned() {
                email.style_slot.signoff_family = sign;
            }
        }
    }
    spread_stranger_voices(world, emails, &greetings, &signoffs);
}

/// One-off strangers each draw one (greeting, signoff) voice pair from
/// a seeded weighted pick: hi-first carries twice any other family's
/// weight (real-inbox dominance) via exact quotas, and the per-sender
/// hash decides which quota unit each stranger takes. A re-draw when
/// the pair would equal the previous (date-ordered) stranger's keeps
/// consecutive strangers from sharing a voice, and the hash picks have
/// no stride, so the sequence never shows a period. One pair per
/// sender keeps a stranger's own mail voice-consistent. Only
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
    fn quota_left<'a>(pool: &[&'a str], dominant: &str, count: usize) -> HashMap<&'a str, usize> {
        let weights: Vec<(&'a str, f64)> = pool
            .iter()
            .map(|&item| (item, if item == dominant { 2.0 } else { 1.0 }))
            .collect();
        let allocated = crate::census::exact_allocation(&weights, count);
        pool.iter()
            .map(|&item| (item, allocated.iter().filter(|&&a| a == item).count()))
            .collect()
    }
    let mut greet_left = quota_left(&greet_pool, "hi_first", strangers.len());
    let mut sign_left = quota_left(&sign_pool, "", strangers.len());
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
