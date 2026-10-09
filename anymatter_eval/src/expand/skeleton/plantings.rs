//! Story-decided corpus-v2 plantings (docs/spec-112-corpus-v2.md §5):
//! the #18 shapes (a relation-bearing machine mail inside a matter,
//! subject-anchored human one-offs, the thin-subject reveal seed),
//! #131's gesture gold and the yearly-series matter pair, and #119's
//! Wise money-in/out event mail, plus the dated gold families —
//! promises, invoice/balance mail, and the signage status stream —
//! whose value tables feed the query layer. Every ruling that puts
//! mail inside a matter keeps the rulebook law: a tie must be visible
//! in the writing, never only in world-authoring notes.
//!
//! All minting appends AFTER the last numbered email so the frozen
//! ids — and the gold key ruling over them — never shift, and every
//! addition is census-guarded like every other post-solver mint: the
//! simulated final volumes must keep every calibration range the lint
//! measures. The gold layer adds the planted memberships right after
//! this pass; the anchoring dial then runs over the final matters.

use super::super::Roster;
use super::clocks::org_zone;
use super::enrichment::meeting_local_times;
use super::filler::{extend_note_context, slot};
use super::outgoing_style;
use super::service_mail::{purpose_context, register_extra_addresses};
use super::{base_email, org_participant, participant, DateMint};
use crate::schema::*;

/// Days the yearly-series occurrence must land inside (the occasion
/// detector's strict window): the school visit matter's representative
/// date (its only member, E074) plus this range must contain the new
/// occurrence's own representative date, in a later calendar year.
const OCCASION_GAP_DAYS: i64 = 363;

pub(super) fn mint_story_plantings(
    name: &str,
    roster: &Roster,
    world: &mut World,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
) -> Result<(), String> {
    if name != "northlight-machine" {
        return Ok(());
    }
    let owner_id = world
        .cast
        .people
        .first()
        .map(|person| person.id.clone())
        .ok_or("plantings: world has no owner person")?;
    let signage_org = org_by_domain(world, roster, "Enseignes Lumière")?;
    let wise_org = org_by_domain(world, roster, "Wise")?;
    let halcyon_org = email_org(world, "E002")
        .or_else(|| person_org(world, "E002"))
        .ok_or("plantings: E002 carries no Halcyon org to mention")?;
    let marc = email_person(world, "E002", true)
        .ok_or("plantings: E002 names no sender person (Marc Tremblay)")?;
    let devi = email_person(world, "E010", false)
        .ok_or("plantings: E010 names no recipient person (Devi Rao)")?;
    let hiroshi = email_person(world, "E010", true)
        .ok_or("plantings: E010 names no sender person (the thin-subject writer)")?;
    let chantal = email_person(world, "E016", true)
        .ok_or("plantings: E016 names no sender person (Chantal Dubois)")?;
    let olivier = email_person(world, "E018", true)
        .ok_or("plantings: E018 names no sender person (Olivier Girard)")?;
    let school = email_org(world, "E074")
        .ok_or("plantings: E074 names no organization (the school sender)")?;
    let school_address =
        email_address(world, "E074").ok_or("plantings: E074 names no sender address")?;

    let ledgerly = org_by_domain(world, roster, "Ledgerly")?;
    let ledgerly_invoices = org_address(&ledgerly, "invoices@")?;
    // The reminder and the status stream speak from their own desks on
    // the sender orgs' domains — fresh registered addresses, the same
    // way the service-mail spread caps issue them — so the billing
    // notices never tip an existing sender into the top-10 band.
    let ledgerly_billing = "billing@ledgerly.example".to_string();
    let signage_production = "production@enseigneslumiere.example".to_string();
    register_extra_addresses(
        world,
        &[
            (ledgerly.id.clone(), ledgerly_billing.clone()),
            (signage_org.id.clone(), signage_production.clone()),
        ],
    );
    let owner_address = person_address(world, &owner_id)?;
    let chantal_address = person_address(world, &chantal)?;
    let marc_address = person_address(world, &marc)?;
    let devi_address = person_address(world, &devi)?;
    let hiroshi_address = person_address(world, &hiroshi)?;

    census_guard(
        world,
        &[
            (signage_org.addresses[0].as_str(), 1), // the order confirmation
            (wise_org.addresses[0].as_str(), 2),
            (school_address.as_str(), 1),
            (ledgerly_invoices.as_str(), 1),
            (ledgerly_billing.as_str(), 1),   // the payment reminder
            (signage_production.as_str(), 3), // the status stream
            (owner_address.as_str(), 1),      // the dated promise
            (chantal_address.as_str(), 2),    // the gesture + the acknowledgement
            (marc_address.as_str(), 1),
            (devi_address.as_str(), 1),
            (hiroshi_address.as_str(), 1),
        ],
        8, // automated additions: the signage order, the Wise pair, the invoice, the reminder, the status stream
        5, // new singleton threads: signage, reveal, occurrence, the Wise pair
        8, // new threads: those five singletons plus the three gold chains
    )?;

    let noon = |year: i32, month: u32, day: u32| {
        chrono::NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|date| date.and_hms_opt(12, 0, 0))
            .ok_or_else(|| format!("plantings: invalid date {year}-{month:02}-{day:02}"))
    };
    // -- #18: relation-bearing machine mail inside a matter. The
    // signage vendor's order confirmation names the Halcyon rebrand
    // work the way a vendor would; the gold files it under M01 and
    // the dial name-evidences it from this note. --
    {
        let id = format!("E{:03}", world.emails.len() + 1);
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let address = signage_org
            .addresses
            .first()
            .cloned()
            .ok_or("plantings: signage org has no address")?;
        let date = noon(2025, 6, 10)?;
        let note = format!(
            "{}; the confirmation covers the café's window-signage order for the Halcyon \
             rebrand — the body names the Halcyon rebrand work and the client café the way \
             a vendor would, states the panel count and the pickup week, and quotes the \
             order reference",
            purpose_context("signage_order", &EmailClass::Transactional),
        );
        push_singleton(
            world,
            mint,
            slots,
            &id,
            &thread_id,
            date,
            EmailClass::Transactional,
            org_participant(world, &signage_org.id, &address),
            &owner_id,
            &note,
        );
        let email = world.emails.last_mut().expect("signage email pushed");
        email.mentions.push(halcyon_org.id.clone());
    }

    // -- #18: E036 is gold M03 (the kickoff confirmation ruling) but
    // its written body never stated the tie. The receipt's charge line
    // now names the work it pays for, machine-class-appropriately. --
    extend_email_note(
        world,
        slots,
        "E036",
        "this receipt's charge line names the work it pays for — the body carries a line \
         item for the Kestrel brand refresh kickoff package, the way a vendor system \
         would, so a reader attributes the charge to that work",
    )?;

    // -- The planting gives the collision tie a designated surface the
    // projection lint can see: the invoice follow-up's reconciliation
    // paragraph names Bob Reyes together with Meridian Bank, and the
    // Meridian designated mention guarantees the org surface lands in
    // the body. --
    {
        let meridian = org_by_domain(world, roster, "Meridian Bank")?;
        extend_email_note(
            world,
            slots,
            "E107",
            "the body names Bob Reyes together with Meridian Bank — he is with Meridian Bank \
             on the vendor side, the counterparty handling payment reconciliation for this \
             account, so a reader can tell which organization he speaks for",
        )?;
        let email = world
            .emails
            .iter_mut()
            .find(|email| email.id == "E107")
            .ok_or("plantings: E107 missing for the Meridian tie")?;
        if !email.mentions.contains(&meridian.id) {
            email.mentions.push(meridian.id.clone());
        }
        email.mentions.sort();
    }

    // -- #18: subject-anchored human one-offs. Their subject IS the
    // nameable thing; the pin holds the matter-named form verbatim
    // and the note names the work so the dial marks the Name form. --
    pin_oneoff_subject(world, slots, "T123", "Brochure proof approval")?;
    pin_oneoff_subject(world, slots, "T095", "Outstanding invoice follow-up")?;

    // -- #132's re-file seed. The thin-subject email (E010, "Planning
    // meeting Thursday") keeps its own gold and its thin subject; a
    // LATER email from the same correspondent reveals the relation in
    // the writing, and the gold files the reveal under M01. The
    // collision pair must stay a pair of singletons, so the reveal
    // opens its own thread and refers back by prose, not by re-titling. --
    {
        let id = format!("E{:03}", world.emails.len() + 1);
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let date = noon(2024, 4, 3)?;
        let note = "note for a follow-up sent weeks after the writer's own planning-meeting \
                    note: the body refers back to the Thursday planning meeting and lays out \
                    the Halcyon rebrand sequence agreed in that meeting, ending with one \
                    small confirmation ask; the earlier note's subject is not repeated";
        let to = email_to_participant(world, "E010")?;
        let mut email = base_email(
            &id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(mint.at_instant(date), chrono::Utc),
            EmailClass::Personal,
            participant(world, &hiroshi),
            vec![to],
            Some(slot(slots, "note", note)),
        );
        email.style_slot = StyleSlot {
            length_words: (40, 90),
            formality: "neutral".to_string(),
            greeting_family: "none".to_string(),
            signoff_family: "none".to_string(),
            typo_budget: 0,
            phone_sent: false,
            subject_shape: "words_3_5".to_string(),
        };
        push_thread_with_email(
            world,
            Thread {
                id: thread_id,
                kind: ThreadKind::Singleton,
                subject_pinned: None,
                collides_with: None,
                emails: vec![id],
                structure: None,
            },
            email,
        );
    }

    // -- #131 gesture gold: pure-gesture replies inside evidenced
    // matter threads. The body adds nothing but the gesture, so the
    // chain is the evidence — preset, and the dial counts it as
    // already-evidenced without minting any anchor directive. --
    let gesture = StyleSlot {
        length_words: (5, 20),
        formality: "casual".to_string(),
        greeting_family: "none".to_string(),
        signoff_family: "none".to_string(),
        typo_budget: 0,
        phone_sent: false,
        subject_shape: "words_3_5".to_string(),
    };
    append_reply(
        world,
        mint,
        slots,
        "T001",
        "E004",
        &marc,
        &owner_id,
        noon(2024, 1, 8)?,
        Language::En,
        gesture.clone(),
        "note for a short congratulation reply in the same thread: the entire body is the \
         gesture, 1-8 words — no names, no organization references, no quoting; pure \
         goodwill from the client toward the studio side, nothing else (no new substance, \
         no question, no task)",
    )?;
    append_reply(
        world,
        mint,
        slots,
        "T002",
        "E007",
        &devi,
        &owner_id,
        noon(2024, 2, 12)?,
        Language::En,
        gesture.clone(),
        "note for a brief well-wishes reply in the same thread: the entire body is the \
         gesture, 1-8 words — no names, no organization references, no quoting; good-luck \
         wishes ahead of the delivery week and nothing else (no new substance, no \
         question, no task)",
    )?;
    append_reply(
        world,
        mint,
        slots,
        "T008",
        "E017",
        &chantal,
        &owner_id,
        noon(2024, 4, 18)?,
        Language::Fr,
        gesture,
        "note pour une réponse de pur remerciement dans le même fil en français : tout le \
         corps est le geste, 1 à 8 mots — aucun nom, aucune référence d'organisation, \
         aucune citation ; des remerciements chaleureux et rien d'autre (aucun contenu \
         nouveau, aucune question, aucune tâche)",
    )?;

    // -- #131 yearly-series pair. The school's studio visit recurs
    // every September; next year's occurrence is its OWN matter (the
    // occasion detector groups the pair by year-stripped name stem
    // and a 300-430 day representative-date gap). Calendar mail keeps
    // the blessed minimum: its own dedicated future-dated event. --
    {
        let id = format!("E{:03}", world.emails.len() + 1);
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let date = noon(2026, 9, 4)?;
        let event_id = format!("EV{:02}", world.timeline.events.len() + 1);
        let visit_date =
            chrono::NaiveDate::from_ymd_opt(2026, 9, 16).ok_or("plantings: visit date invalid")?;
        let (local_start, local_end) = meeting_local_times(&event_id);
        let organizer_zone = org_zone(world, &school.id);
        world.timeline.events.push(Event {
            id: event_id.clone(),
            date: visit_date,
            description: slot(
                slots,
                "note",
                &format!(
                    "one short sentence describing the meeting itself (timeline event \
                     {event_id}: what it is about and who takes part; no date)"
                ),
            ),
            key: None,
            local_start: Some(local_start.clone()),
            local_end: Some(local_end.clone()),
            zone: Some(organizer_zone),
        });
        let note = format!(
            "{}; the body invites the studio to the studio visit on 2026-09-16 — the same \
             September slot as last year's visit — and refers back to how useful that \
             visit was; this invitation schedules a meeting on {visit_date} from \
             {local_start} to {local_end} local time (timeline event {event_id})",
            purpose_context("occasion_invite", &EmailClass::Calendar),
        );
        let sender = org_participant(world, &school.id, &school_address);
        let mut email = base_email(
            &id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(mint.at_instant(date), chrono::Utc),
            EmailClass::Calendar,
            sender,
            vec![participant(world, &owner_id)],
            Some(slot(slots, "note", &note)),
        );
        email.method = Some(CalendarMethod::Request);
        email.event_refs.push(event_id);
        push_thread_with_email(
            world,
            Thread {
                id: thread_id,
                kind: ThreadKind::Singleton,
                subject_pinned: None,
                collides_with: None,
                emails: vec![id],
                structure: None,
            },
            email,
        );
    }

    // -- #119 corpus side: Wise money-out event mail (two sends).
    // Digit-grounded notifications (counterparty, amount, date verbatim),
    // relation-less by the rulebook — no gold rows, tags-only. --
    {
        let id = format!("E{:03}", world.emails.len() + 1);
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let address = wise_org
            .addresses
            .first()
            .cloned()
            .ok_or("plantings: wise org has no address")?;
        let note = format!(
            "{}; the body states verbatim that the studio sent 1,250.00 CAD to Marc \
             Tremblay on 2026-06-15 — the counterparty name, the amount in exactly that \
             digit form, and the date are copied exactly, never reworded",
            purpose_context("wise_out", &EmailClass::Transactional),
        );
        push_singleton(
            world,
            mint,
            slots,
            &id,
            &thread_id,
            noon(2026, 6, 15)?,
            EmailClass::Transactional,
            org_participant(world, &wise_org.id, &address),
            &owner_id,
            &note,
        );
        world
            .emails
            .last_mut()
            .expect("wise money-out to Tremblay pushed")
            .mentions
            .push(marc.clone());
    }
    {
        let id = format!("E{:03}", world.emails.len() + 1);
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let address = wise_org
            .addresses
            .first()
            .cloned()
            .ok_or("plantings: wise org has no address")?;
        let note = format!(
            "{}; the body states verbatim that the studio sent 1,450.00 EUR to Olivier \
             Girard on 2026-09-24 — the counterparty name, the amount in exactly that \
             digit form, and the date are copied exactly, never reworded",
            purpose_context("wise_out", &EmailClass::Transactional),
        );
        push_singleton(
            world,
            mint,
            slots,
            &id,
            &thread_id,
            noon(2026, 9, 24)?,
            EmailClass::Transactional,
            org_participant(world, &wise_org.id, &address),
            &owner_id,
            &note,
        );
        world
            .emails
            .last_mut()
            .expect("wise money-out to Girard pushed")
            .mentions
            .push(olivier);
    }

    // -- Dated gold for the query families: promises with due dates on
    // the Fondation Rivière arc, Ledgerly invoice/balance mail, and the
    // rebrand signage status stream. Each family is a short reply chain
    // whose value table is minted from the same constants as the fill
    // notes — a thread's opening email states its table's position-0
    // value by construction and each change position carries the
    // announcing value_ref, so the tables and the bodies-to-be cannot
    // drift apart. The families join no matter: tags-only, like the
    // Wise pair. --
    let fondation = org_by_domain(world, roster, "Fondation Rivière")?;

    // The promise exchange: the studio owner commits to the
    // annual-report draft date, and the foundation contact's reply
    // commits to the figure hand-off that keeps the date reachable.
    {
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let open_clause = "the annual-report draft will be delivered by 8 May 2026";
        let reply_clause = "the foundation's final numbers will reach the studio by 22 May 2026";
        let open_id = format!("E{:03}", world.emails.len() + 1);
        let open_note = format!(
            "note for the studio owner's message opening a short exchange with the \
             foundation contact about the annual report: she confirms the deliverable \
             and commits to a date — the body carries, word for word, that \
             {open_clause}; the message names the client organization naturally"
        );
        let mut open = base_email(
            &open_id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(
                mint.at_instant(noon(2026, 4, 14)?),
                chrono::Utc,
            ),
            EmailClass::Personal,
            participant(world, &owner_id),
            vec![participant(world, &chantal)],
            Some(slot(slots, "note", &open_note)),
        );
        open.style_slot = outgoing_style(&open_id, Language::En, false);
        open.mentions.push(fondation.id.clone());
        world.emails.push(open);
        let reply_id = format!("E{:03}", world.emails.len() + 1);
        let reply_note = format!(
            "note for the foundation contact's reply in the same exchange: she is glad \
             the date works and makes a commitment of her own — the body carries, word \
             for word, that {reply_clause}; the reply names the client organization \
             naturally"
        );
        let mut reply = base_email(
            &reply_id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(
                mint.at_instant(noon(2026, 4, 16)?),
                chrono::Utc,
            ),
            EmailClass::Personal,
            participant(world, &chantal),
            vec![participant(world, &owner_id)],
            Some(slot(slots, "note", &reply_note)),
        );
        reply.style_slot = outgoing_style(&reply_id, Language::En, true);
        reply.mentions.push(fondation.id.clone());
        world.emails.push(reply);
        push_gold_family(
            world,
            "promise",
            vec![
                TypedValue::Text {
                    text: open_clause.to_string(),
                },
                TypedValue::Text {
                    text: reply_clause.to_string(),
                },
            ],
            &[open_id, reply_id],
        );
    }

    // The Ledgerly money pair: the invoice states what the new plan
    // rate costs, and the reminder moves the balance once a partial
    // payment lands. The reference, amounts, and dates recur verbatim
    // in the bodies so the balance table reads as the mail reads.
    {
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let invoice_note = format!(
            "{}; the body confirms invoice INV-2026-06 for the studio plan at the \
             updated rate — balance due $980.00 by 2026-07-01 — quoting the reference, \
             the amount in exactly that digit form, and the due date verbatim",
            purpose_context("invoice", &EmailClass::Transactional),
        );
        let invoice_id = format!("E{:03}", world.emails.len() + 1);
        world.emails.push(base_email(
            &invoice_id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(
                mint.at_instant(noon(2026, 6, 16)?),
                chrono::Utc,
            ),
            EmailClass::Transactional,
            org_participant(world, &ledgerly.id, &ledgerly_invoices),
            vec![participant(world, &owner_id)],
            Some(slot(slots, "note", &invoice_note)),
        ));
        let reminder_note = format!(
            "{}; the body is a payment reminder for invoice INV-2026-06: after the \
             2026-06-28 partial payment the outstanding balance is $490.00, to be paid \
             by 2026-07-24 — the amount in exactly that digit form and the dates \
             verbatim",
            purpose_context("balance_reminder", &EmailClass::Notification),
        );
        let reminder_id = format!("E{:03}", world.emails.len() + 1);
        world.emails.push(base_email(
            &reminder_id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(
                mint.at_instant(noon(2026, 7, 10)?),
                chrono::Utc,
            ),
            EmailClass::Notification,
            org_participant(world, &ledgerly.id, &ledgerly_billing),
            vec![participant(world, &owner_id)],
            Some(slot(slots, "note", &reminder_note)),
        ));
        push_gold_family(
            world,
            "balance",
            vec![
                TypedValue::Number { number: 980.0 },
                TypedValue::Number { number: 490.0 },
            ],
            &[invoice_id, reminder_id],
        );
    }

    // The signage status stream: the vendor reports the fascia job's
    // march from approved artwork through fabrication to a mounted
    // sign, a 2026 continuation of the rebrand's signage phase.
    {
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let statuses = [
            (
                (2026, 4, 27),
                "the client signed off on the final artwork, so the shop records the \
                 entrance-fascia job as design approved — the status words appear \
                 exactly, and the body names the café",
            ),
            (
                (2026, 5, 19),
                "the fascia panels are in production — the status words appear exactly \
                 — with installation to follow once the crew confirms a week; the body \
                 names the café",
            ),
            (
                (2026, 6, 18),
                "the crew finished mounting the fascia, the job is signage installed — \
                 the status words appear exactly — and photos plus the final receipt \
                 follow separately; the body names the café",
            ),
        ];
        let mut ids = Vec::new();
        for ((year, month, day), status_note) in statuses {
            let id = format!("E{:03}", world.emails.len() + 1);
            let note = format!(
                "{}; {}",
                purpose_context("signage_status", &EmailClass::Transactional),
                status_note
            );
            let mut email = base_email(
                &id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(
                    mint.at_instant(noon(year, month, day)?),
                    chrono::Utc,
                ),
                EmailClass::Transactional,
                org_participant(world, &signage_org.id, &signage_production),
                vec![participant(world, &owner_id)],
                Some(slot(slots, "note", &note)),
            );
            email.mentions.push(halcyon_org.id.clone());
            world.emails.push(email);
            ids.push(id);
        }
        push_gold_family(
            world,
            "status",
            vec![
                TypedValue::Text {
                    text: "design approved".to_string(),
                },
                TypedValue::Text {
                    text: "in production".to_string(),
                },
                TypedValue::Text {
                    text: "signage installed".to_string(),
                },
            ],
            &ids,
        );
    }
    Ok(())
}

/// The disambiguation gold: the external-collaborator Camille gets her
/// studio affiliation on the record, so the five-way first-name
/// near-collision resolves through the one cast member the mail shows
/// together with an organization. She is the recipient of the third
/// owner-sent note — synthesis id E169, transplanted into the frozen
/// scenario as E162, her only mail — and the projection-evidence mint
/// lands the co-mention there once real names exist. Runs after the
/// late person-activity mints (the cast is final only then) and before
/// the gold layer, whose queries resolve her. Failing loudly keeps the
/// mint from silently moving to a different Camille.
pub(super) fn anchor_disambiguation_affiliation(
    world: &mut World,
    roster: &Roster,
) -> Result<(), String> {
    let studio_org = org_by_domain(world, roster, "Northlight Studio")?;
    let duret_id = world
        .emails
        .iter()
        .find(|email| email.id == "E169")
        .and_then(|email| email.to.first().and_then(|to| to.person.clone()))
        .ok_or("the affiliation gold: E169 names no recipient person (the external Camille)")?;
    let duret = world
        .cast
        .people
        .iter_mut()
        .find(|person| person.id == duret_id)
        .ok_or("the affiliation gold: E169's recipient is missing from the cast")?;
    if duret.canonical.role.as_deref() != Some("external") {
        return Err(format!(
            "the affiliation gold: E169 recipient {duret_id} has role {:?}",
            duret.canonical.role
        ));
    }
    if duret.canonical.organization.is_some() {
        return Err(
            "the affiliation gold: the external Camille already carries an organization"
                .to_string(),
        );
    }
    duret.canonical.organization = Some(studio_org.id.clone());
    Ok(())
}

fn org_by_domain(world: &World, roster: &Roster, name: &str) -> Result<Organization, String> {
    let domain = roster
        .organizations
        .iter()
        .find(|org| org.name == name)
        .map(|org| org.domain.clone())
        .ok_or_else(|| format!("plantings: roster names no organization {name}"))?;
    world
        .cast
        .organizations
        .iter()
        .find(|org| org.domain == domain)
        .cloned()
        .ok_or_else(|| format!("plantings: cast carries no organization on {domain}"))
}

fn email_org(world: &World, id: &str) -> Option<Organization> {
    let email = world.emails.iter().find(|email| email.id == id)?;
    let org_id = email.sender.organization.as_deref()?;
    world
        .cast
        .organizations
        .iter()
        .find(|org| org.id == org_id)
        .cloned()
}

fn person_org(world: &World, id: &str) -> Option<Organization> {
    let email = world.emails.iter().find(|email| email.id == id)?;
    let person_id = email.sender.person.as_deref()?;
    let org_id = world
        .cast
        .people
        .iter()
        .find(|person| person.id == person_id)?
        .canonical
        .organization
        .as_deref()?;
    world
        .cast
        .organizations
        .iter()
        .find(|org| org.id == org_id)
        .cloned()
}

fn email_person(world: &World, id: &str, sender: bool) -> Option<String> {
    let email = world.emails.iter().find(|email| email.id == id)?;
    if sender {
        return email.sender.person.clone();
    }
    email.to.first().and_then(|to| to.person.clone())
}

fn email_address(world: &World, id: &str) -> Option<String> {
    world
        .emails
        .iter()
        .find(|email| email.id == id)
        .map(|email| email.sender.address.clone())
}

fn email_to_participant(world: &World, id: &str) -> Result<Participant, String> {
    world
        .emails
        .iter()
        .find(|email| email.id == id)
        .and_then(|email| email.to.first().cloned())
        .ok_or_else(|| format!("plantings: {id} names no recipient to mirror"))
}

fn org_address(org: &Organization, prefix: &str) -> Result<String, String> {
    org.addresses
        .iter()
        .find(|address| address.starts_with(prefix))
        .cloned()
        .ok_or_else(|| format!("plantings: {} exposes no {prefix} address", org.name))
}

fn person_address(world: &World, person_id: &str) -> Result<String, String> {
    world
        .cast
        .people
        .iter()
        .find(|person| person.id == person_id)
        .and_then(|person| person.addresses.first().cloned())
        .ok_or_else(|| format!("plantings: person {person_id} carries no address"))
}

/// Wire a minted reply chain into a dated gold family: change
/// positions carry the announcing value_ref, the thread lands as a
/// linear chain, and the value table is minted from the same constants
/// the notes pin. The opener needs no value_ref — a thread's opening
/// email states its table's position-0 value by construction.
fn push_gold_family(world: &mut World, key: &str, values: Vec<TypedValue>, ids: &[String]) {
    let thread_id = world
        .emails
        .iter()
        .find(|email| email.id == ids[0])
        .map(|email| email.thread.clone())
        .expect("gold family opener pushed before wiring");
    for (position, id) in ids.iter().enumerate().skip(1) {
        world
            .emails
            .iter_mut()
            .find(|email| email.id == *id)
            .expect("gold family email pushed before wiring")
            .value_refs
            .push(ValueRef {
                thread: thread_id.clone(),
                key: key.to_string(),
                position,
            });
    }
    world.threads.push(Thread {
        id: thread_id.clone(),
        kind: ThreadKind::Chain,
        subject_pinned: None,
        collides_with: None,
        emails: ids.to_vec(),
        structure: Some(
            ids.windows(2)
                .map(|pair| StructureEdge {
                    email: pair[1].clone(),
                    parent: pair[0].clone(),
                    omit_references: false,
                })
                .collect(),
        ),
    });
    world.value_tables.push(ValueTable {
        thread: thread_id,
        key: key.to_string(),
        positions: values
            .into_iter()
            .enumerate()
            .map(|(position, value)| ValueAt { position, value })
            .collect(),
    });
}

fn extend_email_note(
    world: &World,
    slots: &mut [(String, String, String)],
    id: &str,
    extra: &str,
) -> Result<(), String> {
    let notes = world
        .emails
        .iter()
        .find(|email| email.id == id)
        .and_then(|email| email.notes.clone())
        .ok_or_else(|| format!("plantings: {id} carries no note to extend"))?;
    let notes = Some(notes);
    extend_note_context(slots, &notes, extra);
    Ok(())
}

fn pin_oneoff_subject(
    world: &mut World,
    slots: &mut [(String, String, String)],
    thread_id: &str,
    subject: &str,
) -> Result<(), String> {
    let thread = world
        .threads
        .iter_mut()
        .find(|thread| thread.id == thread_id)
        .ok_or_else(|| format!("plantings: thread {thread_id} missing for subject pin"))?;
    if thread.emails.len() != 1 {
        return Err(format!(
            "plantings: thread {thread_id} is no one-off ({} emails) — subject pin refused",
            thread.emails.len()
        ));
    }
    thread.subject_pinned = Some(subject.to_string());
    let email_id = thread.emails[0].clone();
    extend_email_note(
        world,
        slots,
        &email_id,
        &format!(
            "the subject line is exactly \"{subject}\" — this one-off is titled by the work itself"
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn push_singleton(
    world: &mut World,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    id: &str,
    thread_id: &str,
    date: chrono::NaiveDateTime,
    class: EmailClass,
    sender: Participant,
    owner_id: &str,
    note: &str,
) {
    let email = base_email(
        id,
        thread_id,
        chrono::DateTime::from_naive_utc_and_offset(mint.at_instant(date), chrono::Utc),
        class,
        sender,
        vec![participant(world, owner_id)],
        Some(slot(slots, "note", note)),
    );
    push_thread_with_email(
        world,
        Thread {
            id: thread_id.to_string(),
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![id.to_string()],
            structure: None,
        },
        email,
    );
}

#[allow(clippy::too_many_arguments)]
fn append_reply(
    world: &mut World,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    thread_id: &str,
    parent_id: &str,
    sender_id: &str,
    owner_id: &str,
    date: chrono::NaiveDateTime,
    language: Language,
    style: StyleSlot,
    note: &str,
) -> Result<(), String> {
    let id = format!("E{:03}", world.emails.len() + 1);
    let to = vec![participant(world, owner_id)];
    let sender = participant(world, sender_id);
    let mut email = base_email(
        &id,
        thread_id,
        chrono::DateTime::from_naive_utc_and_offset(mint.at_instant(date), chrono::Utc),
        EmailClass::Personal,
        sender,
        to,
        Some(slot(slots, "note", note)),
    );
    email.language = language;
    email.style_slot = style;
    // A pure gesture carries no anchor; the reply chain is the whole
    // evidence, so the dial never briefs it toward a name or content
    // form.
    email.evidence = Some(Evidence::Chain);
    let parent_thread = world
        .threads
        .iter()
        .find(|thread| thread.id == thread_id)
        .ok_or_else(|| format!("plantings: gesture thread {thread_id} missing"))?;
    if parent_thread.emails.last().map(String::as_str) != Some(parent_id) {
        return Err(format!(
            "plantings: gesture parent {parent_id} is not the last email of {thread_id}"
        ));
    }
    let structure = parent_thread
        .structure
        .clone()
        .ok_or_else(|| format!("plantings: gesture thread {thread_id} carries no structure"))?;
    let thread = world
        .threads
        .iter_mut()
        .find(|thread| thread.id == thread_id)
        .expect("gesture thread located above");
    thread.emails.push(id.clone());
    let mut structure = structure;
    structure.push(StructureEdge {
        email: id,
        parent: parent_id.to_string(),
        omit_references: false,
    });
    thread.structure = Some(structure);
    world.emails.push(email);
    Ok(())
}

fn push_thread_with_email(world: &mut World, thread: Thread, email: Email) {
    world.threads.push(thread);
    world.emails.push(email);
}

/// Simulate every planned addition against the final calibration
/// ranges, exactly the way the post-solver mint guards do: the top-10
/// concentration, the automated share, the once-sender share, and the
/// singleton-thread share must all hold AFTER the plantings land, or
/// synthesis fails loudly here instead of in the calibration lint.
/// The planned additions arrive as per-address send counts plus the
/// automated/singletons/threads deltas they imply.
fn census_guard(
    world: &World,
    volume_additions: &[(&str, usize)],
    automated_additions: usize,
    singleton_additions: usize,
    thread_additions: usize,
) -> Result<(), String> {
    let added: usize = volume_additions.iter().map(|(_, count)| count).sum();
    let mut volumes: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for email in &world.emails {
        *volumes.entry(email.sender.address.as_str()).or_default() += 1;
    }
    for (address, extra) in volume_additions {
        *volumes.entry(address).or_default() += extra;
    }
    let cal = world.meta.calibration.clone();
    let total_after = world.emails.len() + added;
    let mut sorted: Vec<usize> = volumes.values().copied().collect();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let top10: usize = sorted.iter().take(10).sum();
    if top10 as f64 / total_after as f64 > cal.top10_sender_share.max {
        return Err(format!(
            "plantings: simulated top-10 share {} exceeds {}",
            top10 as f64 / total_after as f64,
            cal.top10_sender_share.max
        ));
    }
    let automated_after = world
        .emails
        .iter()
        .filter(|email| email.class.is_automated())
        .count()
        + automated_additions;
    let automated_share = automated_after as f64 / total_after as f64;
    if automated_share < cal.automated_share.min || automated_share > cal.automated_share.max {
        return Err(format!(
            "plantings: simulated automated share {automated_share:.3} outside the \
             calibration range"
        ));
    }
    let distinct = volumes.len();
    let once = volumes.values().filter(|count| **count == 1).count();
    let once_share = once as f64 / distinct as f64;
    if once_share < cal.senders_appearing_once.min || once_share > cal.senders_appearing_once.max {
        return Err(format!(
            "plantings: simulated once-sender share {once_share:.3} outside the \
             calibration range"
        ));
    }
    let singletons_after = world
        .threads
        .iter()
        .filter(|thread| thread.emails.len() == 1)
        .count()
        + singleton_additions;
    let threads_after = world.threads.len() + thread_additions;
    let singleton_share = singletons_after as f64 / threads_after as f64;
    if singleton_share < cal.singleton_thread_share.min
        || singleton_share > cal.singleton_thread_share.max
    {
        return Err(format!(
            "plantings: simulated singleton share {singleton_share:.3} outside the \
             calibration range"
        ));
    }
    // The yearly-series pair keeps the occasion detector's strict
    // window: E074 (2025-09-06) to the planted occurrence's date.
    let occurrence = chrono::NaiveDate::from_ymd_opt(2026, 9, 4)
        .and_then(|date| date.and_hms_opt(12, 0, 0))
        .expect("occurrence date constant is valid");
    let anchor = world
        .emails
        .iter()
        .find(|email| email.id == "E074")
        .map(|email| email.date)
        .ok_or("plantings: E074 missing for the occasion gap check")?;
    let gap = (occurrence.date() - anchor.date_naive()).num_days();
    if gap != OCCASION_GAP_DAYS {
        return Err(format!(
            "plantings: occasion gap {gap} days is not the intended yearly cadence"
        ));
    }
    Ok(())
}
