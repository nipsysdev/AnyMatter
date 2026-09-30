//! The matter-rulebook gold layer. The mint's roster-driven matters
//! are the CAST structure (which threads exist and who is in them);
//! this table is the ANSWER KEY — the email-by-email rulings locked
//! with the owner, applied as one wholesale replace at the end of
//! synthesize so a skeleton regen reproduces the recalibrated key
//! instead of silently reverting to the six-matter mint. Only
//! world.matters moves: threads, emails, notes, and bodies keep
//! their minted semantics.
//!
//! Rules encoded (the locked rulebook): matters group by relation
//! and subject, never by shared nature; machine mail joins a matter
//! only when the email itself states the tie (E036's kickoff
//! confirmation), otherwise tags-only (E033, E034, E035); human
//! one-offs earn subject-matters; meetings are subjects; a bare
//! social gesture stays tags-only (E126). The mint's type-flavored
//! buckets (M04/M05) are dissolved.

use crate::schema::{Matter, MatterEmail, World};

/// (id, name, summary, [(email, is_primary)], threads) — one row per
/// gold matter, in display order.
const GOLD: &[(&str, &str, &str, &[(&str, bool)], &[&str])] = &[
    ("M01", "Halcyon rebrand", "Refreshing the seasonal menu collateral and window signage for Halcyon Café before the autumn launch.",
        &[("E001", true), ("E002", false), ("E003", false), ("E004", false), ("E005", false), ("E006", false), ("E007", false), ("E008", false), ("E009", false), ("E010", false), ("E111", false), ("E138", false)],
        &["T001", "T002", "T003", "T004", "T099", "T126"]),
    ("M02", "Fondation Rivière annual report", "Annual report layout and river cleanup campaign visuals for Fondation Rivière, pending board sign-off.",
        &[("E011", true), ("E012", false), ("E013", false), ("E014", false), ("E015", false), ("E016", false), ("E017", false), ("E144", false)],
        &["T005", "T006", "T007", "T008", "T132"]),
    ("M03", "Kestrel brand refresh", "Rebranding and packaging update for Kestrel Robotics' education kit line, with a trade show deadline.",
        &[("E018", true), ("E019", false), ("E020", false), ("E021", false), ("E022", false), ("E023", false), ("E024", false), ("E036", false)],
        &["T009", "T010", "T011", "T012", "T024"]),
    ("M06", "Sarah's conference talk", "Campaign assets for Sarah's conference talk, chasing the print run's shifting delivery dates.",
        &[("E004", true)],
        &["T001"]),
    ("M07", "Site vitrine redesign quote", "Inbound quote request from a new correspondent for a brochure-site redesign.",
        &[("E089", true)],
        &["T077"]),
    ("M08", "Fondation Rivière graphic charter", "New-correspondent inquiry about a graphic charter tied to Fondation Rivière; separate from the annual report work.",
        &[("E090", true)],
        &["T078"]),
    ("M09", "Workshop availability", "New correspondent asking about studio availability for a workshop.",
        &[("E091", true)],
        &["T079"]),
    ("M10", "Portfolio review session (31 August 2025)", "Institution calendar invitation to a fall portfolio review session.",
        &[("E073", true)],
        &["T061"]),
    ("M11", "Studio visit (16 September 2025)", "Institution calendar invitation to a studio visit.",
        &[("E074", true)],
        &["T062"]),
    ("M12", "Branding services inquiry", "New correspondent asking about branding services, referred by Noor Haddad.",
        &[("E093", true)],
        &["T081"]),
    ("M13", "Visual identity rates inquiry", "New correspondent asking for pricing details on visual identity work.",
        &[("E094", true)],
        &["T082"]),
    ("M14", "Product demo video inquiry", "Kestrel Robotics correspondent inquiring about a product demo video; separate from the brand refresh.",
        &[("E095", true)],
        &["T083"]),
    ("M15", "Editorial illustration quote", "New correspondent requesting a quote for editorial illustrations.",
        &[("E096", true)],
        &["T084"]),
    ("M16", "Print turnaround inquiry", "New correspondent asking about turnaround times for a small print job.",
        &[("E097", true)],
        &["T085"]),
    ("M17", "Website accessibility audit RFP", "Lumen Health correspondent requesting a proposal for a website accessibility audit.",
        &[("E098", true)],
        &["T086"]),
    ("M18", "Spring campaign brief availability", "New correspondent asking about studio availability for a spring campaign brief.",
        &[("E099", true)],
        &["T087"]),
    ("M19", "Design work quote request", "New correspondent requesting a quote for design work.",
        &[("E100", true)],
        &["T088"]),
    ("M20", "Rebrand rollout kickoff breakfast", "Calendar invitation to a project kickoff breakfast covering the rebrand rollout.",
        &[("E101", true)],
        &["T089"]),
    ("M21", "Print production timelines inquiry", "New correspondent inquiring about print production timelines.",
        &[("E102", true)],
        &["T090"]),
    ("M22", "Photography series collaboration", "Collaboration proposal from a new correspondent on a photography series.",
        &[("E103", true)],
        &["T091"]),
    ("M23", "Design asset usage rights", "Usage-rights clarification request on assets made for Northlight Studio.",
        &[("E104", true)],
        &["T092"]),
    ("M24", "File handoff list confirmation", "Request for Devi Rao to confirm a file handoff list.",
        &[("E105", true)],
        &["T093"]),
    ("M25", "Portfolio review scheduling", "Standalone email about scheduling a portfolio review session.",
        &[("E106", true)],
        &["T094"]),
    ("M26", "Outstanding invoice follow-up", "Chase on a delayed invoice routed through vendor contact Bob Reyes.",
        &[("E107", true)],
        &["T095"]),
    ("M27", "Paper stock samples delivery", "Confirmation that paper stock samples shipped from Atelier Presse.",
        &[("E108", true)],
        &["T096"]),
    ("M28", "Office move contact update", "Updated contact details after an office move.",
        &[("E109", true)],
        &["T097"]),
    ("M29", "Spring roadmap client workshop", "Calendar invitation to a client workshop reviewing the spring roadmap.",
        &[("E110", true)],
        &["T098"]),
    ("M30", "Portfolio review session (22 January 2026)", "Portfolio review session invitation, later cancelled by calendar CANCEL.",
        &[("E092", true)],
        &["T080"]),
    ("M31", "Conference week desk coverage", "Coordinating desk coverage with studio colleague Bob Reyes during a conference week.",
        &[("E113", true)],
        &["T101"]),
    ("M32", "Extended licensing terms", "Negotiating extended licensing terms with vendor contact Olivier Girard.",
        &[("E114", true)],
        &["T102"]),
    ("M33", "Light stand return", "Leftover equipment return after the February shoot.",
        &[("E115", true)],
        &["T103"]),
    ("M34", "Feedback relay from Priya Shah", "Client feedback passed along by Priya Shah.",
        &[("E116", true)],
        &["T104"]),
    ("M35", "Fondation Rivière grant reporting", "Grant reporting format clarification for Fondation Rivière; separate from the annual report work.",
        &[("E117", true)],
        &["T105"]),
    ("M36", "Stock image subscription renewal", "Renewing the studio's stock image subscription.",
        &[("E118", true)],
        &["T106"]),
    ("M37", "Team retro and planning lunch", "Calendar invitation to a team retro and planning lunch closing out the winter sprint.",
        &[("E119", true)],
        &["T107"]),
    ("M38", "Revised deliverable dates", "Confirming revised deliverable dates mentioned by client contact Noor Haddad.",
        &[("E120", true)],
        &["T108"]),
    ("M39", "Project file archiving", "Archiving last year's project files.",
        &[("E121", true)],
        &["T109"]),
    ("M40", "Kestrel billing statements", "Resolving an inconsistency in the Kestrel Robotics billing statements; separate from the brand refresh.",
        &[("E122", true)],
        &["T110"]),
    ("M41", "Skills swap session", "Arranging a skills swap session with studio colleague Tomás Ferreira.",
        &[("E123", true)],
        &["T111"]),
    ("M42", "Printed program typo fix", "Typo fix request on printed collateral.",
        &[("E124", true)],
        &["T112"]),
    ("M43", "Lumen portal HIPAA hosting", "HIPAA-friendly hosting notes request for the Lumen Health portal project.",
        &[("E125", true)],
        &["T113"]),
    ("M44", "Missing courier pickup", "A courier pickup gone missing.",
        &[("E127", true)],
        &["T115"]),
    ("M45", "Q2 launch alignment meeting", "Calendar invitation to a stakeholder alignment meeting about the Q2 launch plan.",
        &[("E128", true)],
        &["T116"]),
    ("M46", "Scope changes from Marc Tremblay", "Scope changes flagged by client contact Marc Tremblay.",
        &[("E129", true)],
        &["T117"]),
    ("M47", "Test shoot studio booking", "Booking studio time for a test shoot.",
        &[("E130", true)],
        &["T118"]),
    ("M48", "Northlight engagement contract renewal", "Contract renewal terms for the Northlight Studio engagement.",
        &[("E131", true)],
        &["T119"]),
    ("M49", "Onboarding handover checklist", "Reviewing the onboarding handover checklist Devi Rao prepared.",
        &[("E132", true)],
        &["T120"]),
    ("M50", "Software license refund request", "Refund request for duplicate software license charges.",
        &[("E133", true)],
        &["T121"]),
    ("M51", "Delivery date follow-up", "Chasing delivery dates promised by vendor contact Bob Reyes.",
        &[("E134", true)],
        &["T122"]),
    ("M52", "Brochure proof approval", "Approving a proof sent by Atelier Presse for the brochure run.",
        &[("E135", true)],
        &["T123"]),
    ("M53", "Password vault update", "Updating the shared password vault.",
        &[("E136", true)],
        &["T124"]),
    ("M54", "Brand presentation (8 March 2026)", "Brand presentation invitation, later cancelled by calendar CANCEL.",
        &[("E137", true)],
        &["T125"]),
    ("M55", "Conference hotel booking change", "Hotel booking change for an upcoming conference.",
        &[("E139", true)],
        &["T127"]),
    ("M56", "Schedule conflict resolution", "Settling a schedule conflict noted by studio colleague Bob Reyes.",
        &[("E140", true)],
        &["T128"]),
    ("M57", "Revised quote request", "Request for a revised quote from vendor contact Olivier Girard.",
        &[("E141", true)],
        &["T129"]),
    ("M58", "Podcast guest invitation", "Invitation to appear as a podcast guest.",
        &[("E142", true)],
        &["T130"]),
    ("M59", "Warm intro from Priya Shah", "Warm introduction relayed by client contact Priya Shah.",
        &[("E143", true)],
        &["T131"]),
    ("M60", "Projector return", "Returning a borrowed projector.",
        &[("E145", true)],
        &["T133"]),
    ("M61", "Style guide finalization", "Two-message follow-up exchange between studio members finalizing the style guide.",
        &[("E146", true), ("E147", false)],
        &["T134"]),
    ("M62", "Thursday client check-in", "Two-message follow-up exchange confirming who presents at Thursday's client check-in.",
        &[("E148", true), ("E149", false)],
        &["T135"]),
    ("M63", "Website accessibility audit request", "A standalone website accessibility audit request from a second correspondent; separate work from the portal RFP.",
        &[("E112", true)],
        &["T100"]),
];

/// Replace the minted matters with the authored rulebook gold. Runs as
/// the last structural act of synthesize, after every pass that reads
/// matter membership for corpus semantics (mentions, crosslinks,
/// queries) — those minted against the cast shape stay untouched.
/// Referential integrity is loud: a gold row naming an email or thread
/// the mint never produced fails synthesis here, not silently in the
/// scorer's lookup misses.
pub(super) fn apply(world: &mut World) -> Result<(), String> {
    let email_ids: std::collections::HashSet<&str> =
        world.emails.iter().map(|e| e.id.as_str()).collect();
    let thread_ids: std::collections::HashSet<&str> =
        world.threads.iter().map(|t| t.id.as_str()).collect();
    for (id, _, _, emails, threads) in GOLD {
        for (email, _) in *emails {
            if !email_ids.contains(*email) {
                return Err(format!("gold matter {id} names unknown email {email}"));
            }
        }
        for thread in *threads {
            if !thread_ids.contains(*thread) {
                return Err(format!("gold matter {id} names unknown thread {thread}"));
            }
        }
    }
    world.matters = GOLD
        .iter()
        .map(|(id, name, summary, emails, threads)| Matter {
            id: (*id).to_string(),
            name: (*name).to_string(),
            summary: (*summary).to_string(),
            emails: emails
                .iter()
                .map(|(email, primary)| MatterEmail {
                    email: (*email).to_string(),
                    primary: *primary,
                })
                .collect(),
            threads: threads.iter().map(|t| (*t).to_string()).collect(),
        })
        .collect();
    Ok(())
}
