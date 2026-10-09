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
//! bucket M04 is dissolved and its id reused as the yearly-series
//! occurrence matter (#131); M05 stays dissolved.

use crate::schema::{Matter, MatterEmail, World};

/// One gold row: the key's ruling over one matter.
struct GoldRow {
    id: &'static str,
    name: &'static str,
    summary: &'static str,
    /// (email id, is the primary member)
    emails: &'static [(&'static str, bool)],
    threads: &'static [&'static str],
}

const GOLD: &[GoldRow] = &[
    GoldRow {
        id: "M01",
        name: "Halcyon rebrand",
        summary: "Refreshing the seasonal menu collateral and window signage for Halcyon Café before the autumn launch.",
        emails: &[("E001", true), ("E002", false), ("E003", false), ("E004", false), ("E005", false), ("E006", false), ("E007", false), ("E008", false), ("E009", false), ("E010", false), ("E111", false), ("E138", false), ("E152", false), ("E153", false), ("E154", false), ("E155", false), ("E173", false), ("E174", false), ("E175", false)],
        threads: &["T001", "T002", "T003", "T004", "T099", "T126", "T138", "T139", "T154"],
    },
    GoldRow {
        id: "M02",
        name: "Fondation Rivière annual report",
        summary: "Annual report layout and river cleanup campaign visuals for Fondation Rivière, pending board sign-off.",
        emails: &[("E011", true), ("E012", false), ("E013", false), ("E014", false), ("E015", false), ("E016", false), ("E017", false), ("E144", false), ("E156", false), ("E169", false), ("E170", false)],
        threads: &["T005", "T006", "T007", "T008", "T132", "T152"],
    },
    GoldRow {
        id: "M03",
        name: "Kestrel brand refresh",
        summary: "Rebranding and packaging update for Kestrel Robotics' education kit line, with a trade show deadline.",
        emails: &[("E018", true), ("E019", false), ("E020", false), ("E021", false), ("E022", false), ("E023", false), ("E024", false), ("E036", false)],
        threads: &["T009", "T010", "T011", "T012", "T024"],
    },
    GoldRow {
        id: "M04",
        name: "Studio visit (16 September 2026)",
        summary: "The school's recurring studio visit, same September slot as the 2025 visit — next year's occurrence of the series.",
        emails: &[("E157", true)],
        threads: &["T140"],
    },
    GoldRow {
        id: "M06",
        name: "Sarah's conference talk",
        summary: "Campaign assets for Sarah's conference talk, chasing the print run's shifting delivery dates.",
        emails: &[("E004", true)],
        threads: &["T001"],
    },
    GoldRow {
        id: "M07",
        name: "Site vitrine redesign quote",
        summary: "Inbound quote request from a new correspondent for a brochure-site redesign.",
        emails: &[("E089", true)],
        threads: &["T077"],
    },
    GoldRow {
        id: "M08",
        name: "Fondation Rivière graphic charter",
        summary: "New-correspondent inquiry about a graphic charter tied to Fondation Rivière; separate from the annual report work.",
        emails: &[("E090", true)],
        threads: &["T078"],
    },
    GoldRow {
        id: "M09",
        name: "Workshop availability",
        summary: "New correspondent asking about studio availability for a workshop.",
        emails: &[("E091", true)],
        threads: &["T079"],
    },
    GoldRow {
        id: "M10",
        name: "Portfolio review session (31 August 2025)",
        summary: "Institution calendar invitation to a fall portfolio review session.",
        emails: &[("E073", true)],
        threads: &["T061"],
    },
    GoldRow {
        id: "M11",
        name: "Studio visit (16 September 2025)",
        summary: "Institution calendar invitation to a studio visit.",
        emails: &[("E074", true)],
        threads: &["T062"],
    },
    GoldRow {
        id: "M12",
        name: "Branding services inquiry",
        summary: "New correspondent asking about branding services, referred by Noor Haddad.",
        emails: &[("E093", true)],
        threads: &["T081"],
    },
    GoldRow {
        id: "M13",
        name: "Visual identity rates inquiry",
        summary: "New correspondent asking for pricing details on visual identity work.",
        emails: &[("E094", true)],
        threads: &["T082"],
    },
    GoldRow {
        id: "M14",
        name: "Product demo video inquiry",
        summary: "Kestrel Robotics correspondent inquiring about a product demo video; separate from the brand refresh.",
        emails: &[("E095", true)],
        threads: &["T083"],
    },
    GoldRow {
        id: "M15",
        name: "Editorial illustration quote",
        summary: "New correspondent requesting a quote for editorial illustrations.",
        emails: &[("E096", true)],
        threads: &["T084"],
    },
    GoldRow {
        id: "M16",
        name: "Print turnaround inquiry",
        summary: "New correspondent asking about turnaround times for a small print job.",
        emails: &[("E097", true)],
        threads: &["T085"],
    },
    GoldRow {
        id: "M17",
        name: "Website accessibility audit RFP",
        summary: "Lumen Health correspondent requesting a proposal for a website accessibility audit.",
        emails: &[("E098", true)],
        threads: &["T086"],
    },
    GoldRow {
        id: "M18",
        name: "Spring campaign brief availability",
        summary: "New correspondent asking about studio availability for a spring campaign brief.",
        emails: &[("E099", true)],
        threads: &["T087"],
    },
    GoldRow {
        id: "M19",
        name: "Design work quote request",
        summary: "New correspondent requesting a quote for design work.",
        emails: &[("E100", true)],
        threads: &["T088"],
    },
    GoldRow {
        id: "M20",
        name: "Rebrand rollout kickoff breakfast",
        summary: "Calendar invitation to a project kickoff breakfast covering the rebrand rollout.",
        emails: &[("E101", true)],
        threads: &["T089"],
    },
    GoldRow {
        id: "M21",
        name: "Print production timelines inquiry",
        summary: "New correspondent inquiring about print production timelines.",
        emails: &[("E102", true)],
        threads: &["T090"],
    },
    GoldRow {
        id: "M22",
        name: "Photography series collaboration",
        summary: "Collaboration proposal from a new correspondent on a photography series.",
        emails: &[("E103", true)],
        threads: &["T091"],
    },
    GoldRow {
        id: "M23",
        name: "Design asset usage rights",
        summary: "Usage-rights clarification request on assets made for Northlight Studio.",
        emails: &[("E104", true)],
        threads: &["T092"],
    },
    GoldRow {
        id: "M24",
        name: "File handoff list confirmation",
        summary: "Request for Devi Rao to confirm a file handoff list.",
        emails: &[("E105", true)],
        threads: &["T093"],
    },
    GoldRow {
        id: "M25",
        name: "Portfolio review scheduling",
        summary: "Standalone email about scheduling a portfolio review session.",
        emails: &[("E106", true)],
        threads: &["T094"],
    },
    GoldRow {
        id: "M26",
        name: "Outstanding invoice follow-up",
        summary: "Chase on a delayed invoice routed through vendor contact Bob Reyes.",
        emails: &[("E107", true)],
        threads: &["T095"],
    },
    GoldRow {
        id: "M27",
        name: "Paper stock samples delivery",
        summary: "Confirmation that paper stock samples shipped from Atelier Presse.",
        emails: &[("E108", true)],
        threads: &["T096"],
    },
    GoldRow {
        id: "M28",
        name: "Office move contact update",
        summary: "Updated contact details after an office move.",
        emails: &[("E109", true)],
        threads: &["T097"],
    },
    GoldRow {
        id: "M29",
        name: "Spring roadmap client workshop",
        summary: "Calendar invitation to a client workshop reviewing the spring roadmap.",
        emails: &[("E110", true)],
        threads: &["T098"],
    },
    GoldRow {
        id: "M30",
        name: "Portfolio review session (22 January 2026)",
        summary: "Portfolio review session invitation, later cancelled by calendar CANCEL.",
        emails: &[("E092", true)],
        threads: &["T080"],
    },
    GoldRow {
        id: "M31",
        name: "Conference week desk coverage",
        summary: "Coordinating desk coverage with studio colleague Bob Reyes during a conference week.",
        emails: &[("E113", true)],
        threads: &["T101"],
    },
    GoldRow {
        id: "M32",
        name: "Extended licensing terms",
        summary: "Negotiating extended licensing terms with vendor contact Olivier Girard.",
        emails: &[("E114", true)],
        threads: &["T102"],
    },
    GoldRow {
        id: "M33",
        name: "Light stand return",
        summary: "Leftover equipment return after the February shoot.",
        emails: &[("E115", true)],
        threads: &["T103"],
    },
    GoldRow {
        id: "M34",
        name: "Feedback relay from Priya Shah",
        summary: "Client feedback passed along by Priya Shah.",
        emails: &[("E116", true)],
        threads: &["T104"],
    },
    GoldRow {
        id: "M35",
        name: "Fondation Rivière grant reporting",
        summary: "Grant reporting format clarification for Fondation Rivière; separate from the annual report work.",
        emails: &[("E117", true)],
        threads: &["T105"],
    },
    GoldRow {
        id: "M36",
        name: "Stock image subscription renewal",
        summary: "Renewing the studio's stock image subscription.",
        emails: &[("E118", true)],
        threads: &["T106"],
    },
    GoldRow {
        id: "M37",
        name: "Team retro and planning lunch",
        summary: "Calendar invitation to a team retro and planning lunch closing out the winter sprint.",
        emails: &[("E119", true)],
        threads: &["T107"],
    },
    GoldRow {
        id: "M38",
        name: "Revised deliverable dates",
        summary: "Confirming revised deliverable dates mentioned by client contact Noor Haddad.",
        emails: &[("E120", true)],
        threads: &["T108"],
    },
    GoldRow {
        id: "M39",
        name: "Project file archiving",
        summary: "Archiving last year's project files.",
        emails: &[("E121", true)],
        threads: &["T109"],
    },
    GoldRow {
        id: "M40",
        name: "Kestrel billing statements",
        summary: "Resolving an inconsistency in the Kestrel Robotics billing statements; separate from the brand refresh.",
        emails: &[("E122", true)],
        threads: &["T110"],
    },
    GoldRow {
        id: "M41",
        name: "Skills swap session",
        summary: "Arranging a skills swap session with studio colleague Tomás Ferreira.",
        emails: &[("E123", true)],
        threads: &["T111"],
    },
    GoldRow {
        id: "M42",
        name: "Printed program typo fix",
        summary: "Typo fix request on printed collateral.",
        emails: &[("E124", true)],
        threads: &["T112"],
    },
    GoldRow {
        id: "M43",
        name: "Lumen portal HIPAA hosting",
        summary: "HIPAA-friendly hosting notes request for the Lumen Health portal project.",
        emails: &[("E125", true)],
        threads: &["T113"],
    },
    GoldRow {
        id: "M44",
        name: "Missing courier pickup",
        summary: "A courier pickup gone missing.",
        emails: &[("E127", true)],
        threads: &["T115"],
    },
    GoldRow {
        id: "M45",
        name: "Q2 launch alignment meeting",
        summary: "Calendar invitation to a stakeholder alignment meeting about the Q2 launch plan.",
        emails: &[("E128", true)],
        threads: &["T116"],
    },
    GoldRow {
        id: "M46",
        name: "Scope changes from Marc Tremblay",
        summary: "Scope changes flagged by client contact Marc Tremblay.",
        emails: &[("E129", true)],
        threads: &["T117"],
    },
    GoldRow {
        id: "M47",
        name: "Test shoot studio booking",
        summary: "Booking studio time for a test shoot.",
        emails: &[("E130", true)],
        threads: &["T118"],
    },
    GoldRow {
        id: "M48",
        name: "Northlight engagement contract renewal",
        summary: "Contract renewal terms for the Northlight Studio engagement.",
        emails: &[("E131", true)],
        threads: &["T119"],
    },
    GoldRow {
        id: "M49",
        name: "Onboarding handover checklist",
        summary: "Reviewing the onboarding handover checklist Devi Rao prepared.",
        emails: &[("E132", true)],
        threads: &["T120"],
    },
    GoldRow {
        id: "M50",
        name: "Software license refund request",
        summary: "Refund request for duplicate software license charges.",
        emails: &[("E133", true)],
        threads: &["T121"],
    },
    GoldRow {
        id: "M51",
        name: "Delivery date follow-up",
        summary: "Chasing delivery dates promised by vendor contact Bob Reyes.",
        emails: &[("E134", true)],
        threads: &["T122"],
    },
    GoldRow {
        id: "M52",
        name: "Brochure proof approval",
        summary: "Approving a proof sent by Atelier Presse for the brochure run.",
        emails: &[("E135", true)],
        threads: &["T123"],
    },
    GoldRow {
        id: "M53",
        name: "Password vault update",
        summary: "Updating the shared password vault.",
        emails: &[("E136", true)],
        threads: &["T124"],
    },
    GoldRow {
        id: "M54",
        name: "Brand presentation (8 March 2026)",
        summary: "Brand presentation invitation, later cancelled by calendar CANCEL.",
        emails: &[("E137", true)],
        threads: &["T125"],
    },
    GoldRow {
        id: "M55",
        name: "Conference hotel booking change",
        summary: "Hotel booking change for an upcoming conference.",
        emails: &[("E139", true)],
        threads: &["T127"],
    },
    GoldRow {
        id: "M56",
        name: "Schedule conflict resolution",
        summary: "Settling a schedule conflict noted by studio colleague Bob Reyes.",
        emails: &[("E140", true)],
        threads: &["T128"],
    },
    GoldRow {
        id: "M57",
        name: "Revised quote request",
        summary: "Request for a revised quote from vendor contact Olivier Girard.",
        emails: &[("E141", true)],
        threads: &["T129"],
    },
    GoldRow {
        id: "M58",
        name: "Podcast guest invitation",
        summary: "Invitation to appear as a podcast guest.",
        emails: &[("E142", true)],
        threads: &["T130"],
    },
    GoldRow {
        id: "M59",
        name: "Warm intro from Priya Shah",
        summary: "Warm introduction relayed by client contact Priya Shah.",
        emails: &[("E143", true)],
        threads: &["T131"],
    },
    GoldRow {
        id: "M60",
        name: "Projector return",
        summary: "Returning a borrowed projector.",
        emails: &[("E145", true)],
        threads: &["T133"],
    },
    GoldRow {
        id: "M61",
        name: "Style guide finalization",
        summary: "Two-message follow-up exchange between studio members finalizing the style guide.",
        emails: &[("E146", true), ("E147", false)],
        threads: &["T134"],
    },
    GoldRow {
        id: "M62",
        name: "Thursday client check-in",
        summary: "Two-message follow-up exchange confirming who presents at Thursday's client check-in.",
        emails: &[("E148", true), ("E149", false)],
        threads: &["T135"],
    },
    GoldRow {
        id: "M63",
        name: "Website accessibility audit request",
        summary: "A standalone website accessibility audit request from a second correspondent; separate work from the portal RFP.",
        emails: &[("E112", true)],
        threads: &["T100"],
    },];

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
    for row in GOLD {
        for (email, _) in row.emails {
            if !email_ids.contains(*email) {
                return Err(format!(
                    "gold matter {} names unknown email {}",
                    row.id, email
                ));
            }
        }
        for thread in row.threads {
            if !thread_ids.contains(*thread) {
                return Err(format!(
                    "gold matter {} names unknown thread {}",
                    row.id, thread
                ));
            }
        }
    }
    world.matters = GOLD
        .iter()
        .map(|row| Matter {
            id: row.id.to_string(),
            name: row.name.to_string(),
            summary: row.summary.to_string(),
            emails: row
                .emails
                .iter()
                .map(|(email, primary)| MatterEmail {
                    email: (*email).to_string(),
                    primary: *primary,
                })
                .collect(),
            threads: row.threads.iter().map(|t| (*t).to_string()).collect(),
            evidence_profile: None,
        })
        .collect();
    Ok(())
}
