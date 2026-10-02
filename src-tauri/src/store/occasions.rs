//! Occasion tags: a governed vocabulary naming recurring SERIES
//! across years ("annual report"), attached to MATTERS — each year's
//! occurrence is its own matter, the tag gathers the years. The
//! vocabulary grows only by the deterministic detector below or by
//! the user; the model never mints a tag.
//!
//! DETECTOR LAW: matters group by a year-stripped, normalized stem
//! of their name; a group qualifies with ≥2 matters spanning ≥2
//! calendar years whose consecutive representative dates (MAX
//! received date over member conversations) all gap 300–430 days —
//! a strictly yearly cadence, so burst shapes (60 days apart) and
//! biennial shapes (730 days apart) reject the whole group. The
//! pass is deterministic: ORDER BY in every query, BTreeMap
//! grouping, and the clock feeds only minted `created_at`.
//!
//! IDENTITY LAW: a series' identity is its MEMBER MATTERS — the
//! occurrences attached to a tag — and the tag NAME is a label.
//! The attach step resolves a qualifying group by membership
//! FIRST, at a QUORUM: a tag any of whose member matters (any
//! source — user assignments count as membership) carries the
//! group's year-stripped stem, equal or fold-similar at the
//! ratio bar below, claims the group only when ≥2 members match
//! or the matching members are a strict majority of the tag's
//! total members — a sole-member tag whose member matches IS the
//! series, while one stray match in a big tag is a misfiling
//! that must not drag the group onto it. Most matching members
//! wins, lowest tag id on ties — with no mint, whatever the tag
//! is now named. Renaming a tag therefore cannot break its
//! series.
//!
//! NAME PATH (only when no membership claims the stem): an
//! existing tag with the same normalized name attaches; else the
//! closest existing normalized name at Levenshtein ratio ≥ 0.92
//! attaches (an "annual reports" tag swallows a freshly detected
//! "annual report") — the ratio is fold-aware, comparing
//! plural-folded forms too so "taxes" and "tax" are one series;
//! only otherwise does the detector mint. User rows are authored and never
//! re-derived — the occasions wipe law in `store/rebuild` flips an
//! auto tag that a user assignment still references to 'user'
//! instead of deleting it.
//!
//! SUPPRESSION LAW: deleting a tag authors a suppression on its
//! normalized name — unless another tag holds an equal or
//! fold-similar name (ratio ≥ 0.92: the series keeps a home in the
//! survivor, so deleting a near-duplicate is cleanup, not
//! rejection) — an authored row surviving every derivation
//! wipe — and a suppressed stem blocks the detector's MINT and its
//! name path — the read side is fold-symmetric: the stem itself
//! or its plural-fold twin blocks, so a family the delete
//! suppressed can never re-mint through the other fold door.
//! Suppression guards names, not members, so a renamed
//! tag's membership still claims the stem (the abandoned-name
//! tombstone narrows to blocking re-minting under that name). A
//! no-survivor delete suppresses the whole
//! fold family — the deleted name, its plural-fold twin, and any
//! stored name at the attach bar — so deleting both twins of a
//! near pair cannot resurrect one through the MINT or NAME path;
//! membership remains the exception (a different tag holding a
//! matching member still claims the series — identity lives in
//! members, and only deleting that tag's members ends the claim).
//! Renaming a tag suppresses the normalized name
//! it abandons and clears a suppression on the name it takes
//! (rename-onto-a-deleted-name un-suppresses, symmetric with
//! create); re-creating a name deletes the suppression (the user
//! outranks the delete). Unassigning a pair authors a pair
//! suppression keyed by the tag's CURRENT normalized name —
//! the detach survives even a derivation wipe that re-mints
//! the series at a fresh tag id — and the detector never
//! auto-attaches a suppressed (matter, name) pair. Assigning
//! the pair again clears it by the tag's current name (assign
//! outranks a past unassign); a rename re-keys the pair rows to
//! the new name — the detach is about the tag object, not the
//! label it wore, so it follows the rename.
//!
//! RECONCILE LAW: every pass runs in one transaction and lands the
//! FULL desired auto-attachment set (minus pairs an authored
//! unassign suppressed) — auto assignments the matters no longer
//! earn are pruned, desired pairs land INSERT OR IGNORE (a user row
//! on the pair is never overwritten), and closest-ratio ties
//! resolve to the first candidate in normalized-name order.
//!
//! PRIVACY: log lines carry counts only — never matter names (they
//! are message-derived).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use unicode_normalization::UnicodeNormalization;

/// Version of the occasions derivation as a set; the stamp law in
/// `store/rebuild` owns the lifecycle (Seed at 1, Wipe on older or
/// unparseable, Keep on newer — a downgrade serves as-is).
pub(crate) const OCCASION_DERIVATION_VERSION: u64 = 1;

/// Consecutive-date gap window (days) a series must hold everywhere
/// to count as yearly: ~10–14 months, strict.
const MIN_YEAR_GAP_DAYS: i64 = 300;
const MAX_YEAR_GAP_DAYS: i64 = 430;

/// Levenshtein ratio at which an existing tag counts as the same
/// series as a freshly detected one.
const NEAR_DUP_RATIO: f64 = 0.92;

/// Softer ratio the suggestion surface uses: close matches are
/// offered as alternatives, never as blockers.
const SUGGESTION_RATIO: f64 = 0.80;

/// Cap on a stored tag name's normalized form (chars): the
/// Levenshtein ratio is O(n·m), so an unbounded name is a compute
/// hazard, not a vocabulary entry. Over-long detector stems are
/// skipped, never truncated; user creates and renames refuse.
const MAX_TAG_NAME_CHARS: usize = 200;

const SECONDS_PER_DAY: i64 = 86_400;

/// One governed tag: identity, display name, and who authored it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OccasionTag {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) origin: String,
}

/// Row counts of one detector pass — counts only, never names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OccasionCounts {
    pub(crate) minted: u64,
    pub(crate) attached: u64,
    /// Auto assignments the prune removed this pass.
    pub(crate) pruned: u64,
}

/// The normalization twin every tag name carries. Pipeline order is
/// load-bearing: NFKD decomposes and combining marks strip (accents
/// go), NFKC re-composes what remains so compatibility twins
/// (fullwidth forms) collapse to one shape, a small casefold set
/// maps the Latin twins lowercasing misses (ſ→s, ß→ss), then
/// lowercasing finishes — with combining marks stripped once more,
/// because lowercasing re-emits them for chars like İ ("i" plus a
/// combining dot) — every non-alphanumeric char maps to a space,
/// whitespace runs collapse, trim. Plurals stay distinct in
/// the stored twin ("tags" != "tag") — the plural fold is a
/// comparison device in [`near_similarity`], never part of the key.
pub(crate) fn normalize_tag_name(input: &str) -> String {
    let stripped: String = input
        .chars()
        .nfkd()
        .filter(|&c| !unicode_normalization::char::is_combining_mark(c))
        .collect();
    let mut out = String::with_capacity(stripped.len());
    let mut pending_space = true;
    for c in stripped.chars().nfkc() {
        for lc in c.to_lowercase() {
            if unicode_normalization::char::is_combining_mark(lc) {
                continue;
            }
            if let Some(folded) = casefold_delta(lc) {
                out.push_str(folded);
                pending_space = false;
            } else if lc.is_alphanumeric() {
                out.push(lc);
                pending_space = false;
            } else if !pending_space {
                out.push(' ');
                pending_space = true;
            }
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// The full case-folding deltas `to_lowercase` misses on the Latin
/// side — the casefold-only twins that would otherwise stay
/// distinct ("ſtraße" vs "strasse").
fn casefold_delta(c: char) -> Option<&'static str> {
    match c {
        'ſ' => Some("s"),
        'ß' => Some("ss"),
        _ => None,
    }
}

/// Words the fold never touches: their folded form is an
/// unrelated word's singular ("news" → "new"), so folding would
/// bridge two distinct series.
const PLURAL_FOLD_STOPLIST: [&str; 1] = ["news"];

/// Plural-folded comparison form of a normalized name: from the
/// FINAL word only, one trailing 's' or 'x' strips, then one
/// trailing 'e' — each strip only while the word keeps ≥ 3 chars.
/// The second strip closes the English -es plurals ("taxes"→"tax",
/// "boxes"→"box") and the French -e/-es pairs ("taxe" and "taxes"
/// both fold to "tax"); "reports" folds to "report". A final word
/// on the stoplist folds to itself. The fold feeds
/// similarity comparisons only — the stored twin stays exact.
fn plural_fold(normalized: &str) -> String {
    let (head, word) = normalized.rsplit_once(' ').unwrap_or(("", normalized));
    if PLURAL_FOLD_STOPLIST.contains(&word) {
        return normalized.to_string();
    }
    let folded = strip_final_char(strip_final_char(word, "sx"), "e");
    match head {
        "" => folded.to_string(),
        _ => format!("{head} {folded}"),
    }
}

/// `word` minus one trailing char from `tails`, kept only while the
/// remainder holds ≥ 3 chars.
fn strip_final_char<'a>(word: &'a str, tails: &str) -> &'a str {
    word.strip_suffix(|c: char| tails.contains(c))
        .filter(|stem| stem.chars().count() >= 3)
        .unwrap_or(word)
}

/// Ratio = 1 - distance/max(len_a, len_b) on normalized strings.
fn similarity(a: &str, b: &str) -> f64 {
    let max = a.chars().count().max(b.chars().count());
    if max == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f64 / max as f64
}

/// Fold-aware ratio for the attach bar and the suggestion surface:
/// the better of the raw and plural-folded ratios, so a detected
/// stem resolves onto an existing plural twin instead of minting a
/// visible near-duplicate.
fn near_similarity(a: &str, b: &str) -> f64 {
    similarity(a, b).max(similarity(&plural_fold(a), &plural_fold(b)))
}

/// Remove standalone 4-digit year tokens (19xx/20xx at word
/// boundaries) from the original name. Runs over maximal
/// alphanumeric runs, so a run is word-bounded by construction:
/// "2024" goes, "AR2024" and "20245" stay.
fn strip_year_tokens(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_alphanumeric() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let is_year = word.len() == 4
                && word.chars().all(|c| c.is_ascii_digit())
                && (word.starts_with("19") || word.starts_with("20"));
            if !is_year {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// The year-stripped, normalized stem a matter's name groups and
/// member-matches by.
fn name_stem(name: &str) -> String {
    normalize_tag_name(&strip_year_tokens(name))
}

/// Classic two-row DP over chars; the vocabulary is small and the
/// ratio needs an exact distance.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Calendar year of a unix-seconds timestamp (proleptic Gregorian,
/// civil-from-days).
fn calendar_year(secs: i64) -> i64 {
    let days = secs.div_euclid(SECONDS_PER_DAY);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y + 1
    } else {
        y
    }
}

struct MatterCandidate {
    entity_id: i64,
    name: String,
    representative_date: i64,
}

/// Matters with at least one dated message, representative date =
/// MAX(date_received) over their member conversations (the
/// MAX-per-conversation rollup shape the briefing reads use).
fn dated_matters(conn: &Connection) -> rusqlite::Result<Vec<MatterCandidate>> {
    let mut stmt = conn.prepare(
        "SELECT m.entity_id, m.name, MAX(msg.date_received) AS representative
           FROM matters m
           JOIN matter_members mm ON mm.matter_entity_id = m.entity_id
           JOIN messages msg ON msg.conversation_id = mm.conversation_id
          WHERE msg.date_received IS NOT NULL
          GROUP BY m.entity_id, m.name
          ORDER BY m.entity_id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(MatterCandidate {
            entity_id: r.get(0)?,
            name: r.get(1)?,
            representative_date: r.get(2)?,
        })
    })?;
    rows.collect()
}

/// ≥2 matters across ≥2 distinct calendar years.
fn qualifies(group: &[MatterCandidate]) -> bool {
    group.len() >= 2
        && group
            .iter()
            .map(|m| calendar_year(m.representative_date))
            .collect::<BTreeSet<_>>()
            .len()
            >= 2
}

/// Every consecutive gap (days) must lie in [300, 430] — one
/// violation rejects the whole group. Input is date-sorted.
fn gaps_strictly_yearly(sorted: &[MatterCandidate]) -> bool {
    sorted.windows(2).all(|pair| {
        let gap_days = pair[1]
            .representative_date
            .saturating_sub(pair[0].representative_date)
            .div_euclid(SECONDS_PER_DAY);
        (MIN_YEAR_GAP_DAYS..=MAX_YEAR_GAP_DAYS).contains(&gap_days)
    })
}

/// The earliest matter's original name with year tokens removed and
/// separators trimmed; an empty result falls back to the stem key.
/// Control chars collapse to spaces first — matter names are
/// model-extracted and may carry them, and the display twin must be
/// as clean as the normalized one.
fn display_name_for(earliest_name: &str, stem_key: &str) -> String {
    let trimmed = strip_year_tokens(earliest_name)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    if trimmed.is_empty() {
        stem_key.to_string()
    } else {
        trimmed
    }
}

/// Resolve the tag a qualifying group lands on by NAME — the
/// secondary path, run only when no tag's membership claims the
/// stem: exact normalized match attaches, the closest fold-aware
/// ratio ≥ 0.92 attaches (ties keep the first candidate —
/// `existing` iterates in normalized-name order), else mint with
/// origin='auto'. `existing` (id, normalized_name) stays sorted by
/// normalized_name — mints land in their sorted slot, keeping
/// later groups honest.
fn resolve_tag(
    conn: &Connection,
    existing: &mut Vec<(i64, String)>,
    display: &str,
    stem_key: &str,
    now_ms: u64,
) -> rusqlite::Result<(i64, bool)> {
    if let Some((id, _)) = existing
        .iter()
        .find(|(_, normalized)| normalized.as_str() == stem_key)
    {
        return Ok((*id, false));
    }
    let mut best: Option<(f64, i64)> = None;
    for (id, normalized) in &*existing {
        let ratio = near_similarity(normalized, stem_key);
        if ratio < NEAR_DUP_RATIO {
            continue;
        }
        match best {
            Some((ahead, _)) if ahead >= ratio => {}
            _ => best = Some((ratio, *id)),
        }
    }
    if let Some((_, id)) = best {
        return Ok((id, false));
    }
    conn.execute(
        "INSERT INTO occasion_tags (name, normalized_name, origin, created_at_unix_ms)
         VALUES (?1, ?2, 'auto', ?3)",
        params![display, stem_key, now_ms as i64],
    )?;
    let id = conn.last_insert_rowid();
    let slot = existing.partition_point(|(_, normalized)| normalized.as_str() < stem_key);
    existing.insert(slot, (id, stem_key.to_string()));
    Ok((id, true))
}

/// Suppressed normalized names — authored delete markers the
/// detector must honor.
fn suppressed_names(conn: &Connection) -> rusqlite::Result<BTreeSet<String>> {
    let mut stmt = conn.prepare("SELECT normalized_name FROM occasion_suppressions")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// Suppressed (matter, tag name) pairs, keyed matter → suppressed
/// normalized names — authored unassign markers the detector must
/// honor: a suppressed matter-name pair never lands as auto, and the
/// name key keeps holding across a re-mint at a fresh tag id.
fn suppressed_pairs(conn: &Connection) -> rusqlite::Result<BTreeMap<i64, BTreeSet<String>>> {
    let mut stmt = conn
        .prepare("SELECT matter_entity_id, tag_normalized_name FROM occasion_pair_suppressions")?;
    let mut out: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (matter_entity_id, tag_normalized_name) = row?;
        out.entry(matter_entity_id)
            .or_default()
            .insert(tag_normalized_name);
    }
    Ok(out)
}

/// Member matters' year-stripped stems per live tag — the
/// membership the attach step resolves by. Any source counts: a
/// user-assigned matter is as much a member as an auto-attached
/// one, and the matter's CURRENT name feeds the stem.
fn member_stems_by_tag(conn: &Connection) -> rusqlite::Result<BTreeMap<i64, Vec<String>>> {
    let mut stmt = conn.prepare(
        "SELECT mot.occasion_tag_id, m.name
           FROM matter_occasion_tags mot
           JOIN occasion_tags t ON t.id = mot.occasion_tag_id
           JOIN matters m ON m.entity_id = mot.matter_entity_id
          ORDER BY mot.occasion_tag_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for row in rows {
        let (tag_id, matter_name) = row?;
        let stem = name_stem(&matter_name);
        // Match-only input: skip over-long stems so a pathological
        // matter name cannot feed unbounded similarity pairs.
        if !stem.is_empty() && stem.chars().count() <= MAX_TAG_NAME_CHARS {
            out.entry(tag_id).or_default().push(stem);
        }
    }
    Ok(out)
}

/// The membership winner for a qualifying stem: the tag whose
/// member stems claim it most (equal, or fold-similar at the
/// attach bar — an exact stem rides at ratio 1.0), ties resolve
/// to the lowest tag id — but a tag claims only at QUORUM: ≥2
/// matching members, or a strict majority of the tag's total
/// members (a sole-member tag whose member matches IS the series;
/// one stray match in a big tag is a misfiling, not a claim — the
/// group falls through to the name path). `members` iterates in
/// ascending tag-id order, so an earlier equal candidate sticks.
fn member_match_tag(members: &BTreeMap<i64, Vec<String>>, stem: &str) -> Option<i64> {
    let mut best: Option<(usize, i64)> = None;
    for (tag_id, stems) in members {
        let matching = stems
            .iter()
            .filter(|s| near_similarity(s, stem) >= NEAR_DUP_RATIO)
            .count();
        let total = stems.len();
        if matching < 2 && matching * 2 <= total {
            continue;
        }
        match best {
            Some((count, _)) if count >= matching => {}
            _ => best = Some((matching, *tag_id)),
        }
    }
    best.map(|(_, tag_id)| tag_id)
}

/// Prune auto assignments outside `desired`, then land `desired`
/// with INSERT OR IGNORE — a user-source row on a pair is never
/// touched and never overwritten. Returns how many pairs landed and
/// how many stale auto rows were pruned.
fn reconcile_auto_attachments(
    tx: &Transaction,
    desired: &BTreeSet<(i64, i64)>,
) -> rusqlite::Result<(u64, u64)> {
    let mut stale: Vec<(i64, i64)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT matter_entity_id, occasion_tag_id
               FROM matter_occasion_tags
              WHERE source = 'auto'",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for row in rows {
            let pair = row?;
            if !desired.contains(&pair) {
                stale.push(pair);
            }
        }
    }
    let mut pruned = 0u64;
    for (matter_entity_id, occasion_tag_id) in &stale {
        pruned += tx.execute(
            "DELETE FROM matter_occasion_tags
              WHERE matter_entity_id = ?1 AND occasion_tag_id = ?2 AND source = 'auto'",
            params![matter_entity_id, occasion_tag_id],
        )? as u64;
    }
    let mut attached = 0u64;
    for (matter_entity_id, occasion_tag_id) in desired {
        attached += tx.execute(
            "INSERT OR IGNORE INTO matter_occasion_tags
                 (matter_entity_id, occasion_tag_id, source)
             VALUES (?1, ?2, 'auto')",
            params![matter_entity_id, occasion_tag_id],
        )? as u64;
    }
    Ok((attached, pruned))
}

/// Detect yearly series over matters and reconcile the full desired
/// auto-attachment set in one transaction. Pure function of the
/// store's rows plus `now_ms`, which feeds only minted `created_at`.
/// Idempotent: the mint guard reuses existing tags, desired pairs
/// land INSERT OR IGNORE, and stale auto assignments are pruned. A
/// qualifying group resolves by MEMBERSHIP first — the tag whose
/// member matters' stems claim the stem at quorum (≥2 matching
/// members or a strict majority; most matching members, lowest tag
/// id on ties) attaches with no mint, whatever the tag is now
/// named. A suppressed normalized name — itself or its
/// plural-fold twin — blocks only the mint and name paths, never
/// the membership path; a suppressed
/// (matter, tag name) pair never lands as auto — the name key
/// holds across a re-mint at a fresh tag id. A stem over the name
/// cap skips its group: it cannot be stored, and truncation would
/// lie.
pub(crate) fn detect_occasions(conn: &Connection, now_ms: u64) -> rusqlite::Result<OccasionCounts> {
    let tx = conn.unchecked_transaction()?;
    let mut groups: BTreeMap<String, Vec<MatterCandidate>> = BTreeMap::new();
    for matter in dated_matters(&tx)? {
        let stem = name_stem(&matter.name);
        if stem.is_empty() || stem.chars().count() > MAX_TAG_NAME_CHARS {
            continue;
        }
        groups.entry(stem).or_default().push(matter);
    }
    let suppressed = suppressed_names(&tx)?;
    let pair_suppressions = suppressed_pairs(&tx)?;
    let member_stems = member_stems_by_tag(&tx)?;
    let mut existing: Vec<(i64, String)> = {
        let mut stmt =
            tx.prepare("SELECT id, normalized_name FROM occasion_tags ORDER BY normalized_name")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut counts = OccasionCounts::default();
    let mut desired: BTreeSet<(i64, i64)> = BTreeSet::new();
    for (stem_key, mut group) in groups {
        if !qualifies(&group) {
            continue;
        }
        group.sort_by(|a, b| {
            a.representative_date
                .cmp(&b.representative_date)
                .then_with(|| a.entity_id.cmp(&b.entity_id))
        });
        if !gaps_strictly_yearly(&group) {
            continue;
        }
        if let Some(tag_id) = member_match_tag(&member_stems, &stem_key) {
            desired.extend(group.iter().map(|matter| (matter.entity_id, tag_id)));
            continue;
        }
        if suppressed.contains(&stem_key) || suppressed.contains(&plural_fold(&stem_key)) {
            continue;
        }
        let display = display_name_for(&group[0].name, &stem_key);
        let (tag_id, minted) = resolve_tag(&tx, &mut existing, &display, &stem_key, now_ms)?;
        counts.minted += u64::from(minted);
        desired.extend(group.iter().map(|matter| (matter.entity_id, tag_id)));
    }
    let name_by_id: BTreeMap<i64, String> = existing.into_iter().collect();
    desired.retain(|(matter_entity_id, occasion_tag_id)| {
        match (
            name_by_id.get(occasion_tag_id),
            pair_suppressions.get(matter_entity_id),
        ) {
            (Some(name), Some(names)) => !names.contains(name),
            _ => true,
        }
    });
    (counts.attached, counts.pruned) = reconcile_auto_attachments(&tx, &desired)?;
    tx.commit()?;
    Ok(counts)
}

// ---- user API (correction seam; store functions only) ----

pub(crate) fn list_occasion_tags(conn: &Connection) -> rusqlite::Result<Vec<OccasionTag>> {
    let mut stmt =
        conn.prepare("SELECT id, name, origin FROM occasion_tags ORDER BY normalized_name")?;
    let rows = stmt.query_map([], |r| {
        Ok(OccasionTag {
            id: r.get(0)?,
            name: r.get(1)?,
            origin: r.get(2)?,
        })
    })?;
    rows.collect()
}

/// Existing tags close to `name` (fold-aware ratio ≥ 0.80 on
/// normalized forms), excluding the exact normalized match — the
/// surface shows near matches as suggestions, never blocks on
/// them. A normalized input over the name cap returns empty: the
/// Levenshtein ratio stays bounded, and nothing sane can be
/// suggested against a novel over-long name.
pub(crate) fn occasion_tag_suggestions(
    conn: &Connection,
    name: &str,
) -> rusqlite::Result<Vec<OccasionTag>> {
    let target = normalize_tag_name(name);
    if target.chars().count() > MAX_TAG_NAME_CHARS {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT id, name, normalized_name, origin FROM occasion_tags ORDER BY normalized_name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            OccasionTag {
                id: r.get(0)?,
                name: r.get(1)?,
                origin: r.get(3)?,
            },
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (tag, normalized) = row?;
        if normalized != target && near_similarity(&normalized, &target) >= SUGGESTION_RATIO {
            out.push(tag);
        }
    }
    Ok(out)
}

/// Author a tag. A normalized twin of an existing tag refuses — the
/// caller surfaces suggestions and the user decides; never auto-merge.
/// A normalized name over the cap refuses outright. Creating clears
/// any suppression on the normalized name: the user re-creating a
/// deleted name outranks the delete. The suppression clear, the
/// existence probe, and the INSERT commit as one transaction.
pub(crate) fn create_occasion_tag(
    conn: &Connection,
    name: &str,
    now_ms: u64,
) -> rusqlite::Result<i64> {
    let normalized = normalize_tag_name(name);
    if normalized.is_empty() {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag name is empty".to_string(),
        ));
    }
    if normalized.chars().count() > MAX_TAG_NAME_CHARS {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag name is too long".to_string(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM occasion_tags WHERE normalized_name = ?1)",
        [&normalized],
        |r| r.get(0),
    )?;
    if exists {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag already exists".to_string(),
        ));
    }
    tx.execute(
        "DELETE FROM occasion_suppressions WHERE normalized_name = ?1",
        [&normalized],
    )?;
    tx.execute(
        "INSERT INTO occasion_tags (name, normalized_name, origin, created_at_unix_ms)
         VALUES (?1, ?2, 'user', ?3)",
        params![name.trim(), normalized, now_ms as i64],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(id)
}

/// Rename a tag: name and normalized twin update together (a twin
/// clash refuses, and a normalized name over the cap refuses
/// outright), and the user investment flips origin to 'user'
/// for the tag and every assignment it carries, so the prune never
/// strips a renamed tag's rows. The rename suppresses the normalized
/// name it abandons (the detector must stop claiming it) and clears
/// a suppression on the name it takes (rename-onto-a-deleted-name
/// un-suppresses, symmetric with create).
pub(crate) fn rename_occasion_tag(
    conn: &Connection,
    id: i64,
    new_name: &str,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let normalized = normalize_tag_name(new_name);
    if normalized.is_empty() {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag name is empty".to_string(),
        ));
    }
    if normalized.chars().count() > MAX_TAG_NAME_CHARS {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag name is too long".to_string(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    let old_normalized: Option<String> = tx
        .query_row(
            "SELECT normalized_name FROM occasion_tags WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(old_normalized) = old_normalized else {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag not found".to_string(),
        ));
    };
    let clash: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM occasion_tags WHERE normalized_name = ?1 AND id != ?2)",
        params![normalized, id],
        |r| r.get(0),
    )?;
    if clash {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag already exists".to_string(),
        ));
    }
    tx.execute(
        "UPDATE occasion_tags SET name = ?2, normalized_name = ?3, origin = 'user'
          WHERE id = ?1",
        params![id, new_name.trim(), normalized],
    )?;
    tx.execute(
        "UPDATE matter_occasion_tags SET source = 'user' WHERE occasion_tag_id = ?1",
        params![id],
    )?;
    // A pair suppression names the tag it detached from; a rename is
    // the same tag object under a new label, so the detaches follow
    // it. OR REPLACE: a deleted tag can leave ghost rows keyed by
    // the name being taken, and the live detach outranks them.
    tx.execute(
        "UPDATE OR REPLACE occasion_pair_suppressions SET tag_normalized_name = ?2
          WHERE tag_normalized_name = ?1",
        params![old_normalized, normalized],
    )?;
    if old_normalized != normalized {
        tx.execute(
            "INSERT OR REPLACE INTO occasion_suppressions (normalized_name, created_at_unix_ms)
             VALUES (?1, ?2)",
            params![old_normalized, now_ms as i64],
        )?;
    }
    tx.execute(
        "DELETE FROM occasion_suppressions WHERE normalized_name = ?1",
        [&normalized],
    )?;
    tx.commit()
}

/// Delete a tag and every assignment of it, authoring a suppression
/// on its normalized name so the detector never re-mints it — unless
/// another tag's name is equal or fold-similar (ratio ≥ 0.92): the
/// series keeps a home in the survivor, and deleting a near-duplicate
/// is cleanup, not rejection. With no survivor the suppression
/// covers the deleted tag's whole fold family — deleting both twins
/// of a near pair must not resurrect one on the next detect. The
/// suppression write is idempotent (OR REPLACE), so a name suppressed
/// by an earlier delete or rename never blocks this one; re-creating
/// or renaming onto the name clears the suppression.
pub(crate) fn delete_occasion_tag(conn: &Connection, id: i64, now_ms: u64) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let normalized: Option<String> = tx
        .query_row(
            "SELECT normalized_name FROM occasion_tags WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(normalized) = normalized else {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag not found".to_string(),
        ));
    };
    tx.execute(
        "DELETE FROM matter_occasion_tags WHERE occasion_tag_id = ?1",
        params![id],
    )?;
    tx.execute("DELETE FROM occasion_tags WHERE id = ?1", params![id])?;
    // The twin probe runs after the delete, so the surviving rows
    // alone decide whether the series keeps a home.
    let survivor_holds_the_series = {
        let mut stmt = tx.prepare("SELECT normalized_name FROM occasion_tags")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    }
    .iter()
    .any(|other| near_similarity(other, &normalized) >= NEAR_DUP_RATIO);
    if !survivor_holds_the_series {
        for name in suppression_family(&tx, &normalized)? {
            tx.execute(
                "INSERT OR REPLACE INTO occasion_suppressions (normalized_name, created_at_unix_ms)
                 VALUES (?1, ?2)",
                params![name, now_ms as i64],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The names a no-survivor delete suppresses: the deleted name, its
/// plural-fold twin, and every stored name at the attach bar —
/// existing tags and tombstoned deletes alike. The survivor probe
/// already ran the same ratio over the surviving tags, so no live
/// tag reaches the bar here; tombstones re-assert idempotently. The
/// fold twin is the member no scan can find: an earlier delete whose
/// near-twin survived wrote no suppression, so the twin's name lives
/// on only as this fold — suppressing it closes the
/// delete-both-twins resurrect hole.
fn suppression_family(conn: &Connection, deleted: &str) -> rusqlite::Result<BTreeSet<String>> {
    let mut family = BTreeSet::from([deleted.to_string(), plural_fold(deleted)]);
    for sql in [
        "SELECT normalized_name FROM occasion_tags",
        "SELECT normalized_name FROM occasion_suppressions",
    ] {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for name in rows {
            let name = name?;
            if near_similarity(&name, deleted) >= NEAR_DUP_RATIO {
                family.insert(name);
            }
        }
    }
    Ok(family)
}

/// Attach a tag to a matter as an authored user row — a user attach
/// outranks the auto source on the pair and clears any past unassign
/// suppression by the tag's current normalized name. One
/// transaction: a crash between the suppression clear and the upsert
/// can never erase the authored marker while leaving the pair
/// detached. Authored rows survive every derivation wipe.
pub(crate) fn assign_occasion_tag(
    conn: &Connection,
    matter_entity_id: i64,
    occasion_tag_id: i64,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let normalized: Option<String> = tx
        .query_row(
            "SELECT normalized_name FROM occasion_tags WHERE id = ?1",
            params![occasion_tag_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(normalized) = normalized else {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion tag not found".to_string(),
        ));
    };
    let matter_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM matters WHERE entity_id = ?1)",
        params![matter_entity_id],
        |r| r.get(0),
    )?;
    if !matter_exists {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion matter not found".to_string(),
        ));
    }
    tx.execute(
        "DELETE FROM occasion_pair_suppressions
           WHERE matter_entity_id = ?1 AND tag_normalized_name = ?2",
        params![matter_entity_id, normalized],
    )?;
    tx.execute(
        "INSERT INTO matter_occasion_tags (matter_entity_id, occasion_tag_id, source)
         VALUES (?1, ?2, 'user')
         ON CONFLICT(matter_entity_id, occasion_tag_id) DO UPDATE SET source = 'user'",
        params![matter_entity_id, occasion_tag_id],
    )?;
    tx.commit()
}

/// Remove a tag assignment from a matter, whatever its source. The
/// tag's normalized name is fetched before the pair delete: a pair
/// can reference a vanished tag, and the delete must still land —
/// nothing to suppress, the tag no longer exists. When the tag
/// lives, a pair suppression keyed by its current normalized name
/// keeps the detector from auto-attaching that matter-name pair
/// again — even after a wipe re-mints the series at a new tag id;
/// assigning the pair back clears it by the then-current name.
pub(crate) fn unassign_occasion_tag(
    conn: &Connection,
    matter_entity_id: i64,
    occasion_tag_id: i64,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let normalized: Option<String> = tx
        .query_row(
            "SELECT normalized_name FROM occasion_tags WHERE id = ?1",
            params![occasion_tag_id],
            |r| r.get(0),
        )
        .optional()?;
    let gone = tx.execute(
        "DELETE FROM matter_occasion_tags
           WHERE matter_entity_id = ?1 AND occasion_tag_id = ?2",
        params![matter_entity_id, occasion_tag_id],
    )?;
    if gone == 0 {
        return Err(rusqlite::Error::InvalidParameterName(
            "occasion assignment not found".to_string(),
        ));
    }
    let Some(normalized) = normalized else {
        return tx.commit();
    };
    tx.execute(
        "INSERT OR REPLACE INTO occasion_pair_suppressions
             (matter_entity_id, tag_normalized_name, created_at_unix_ms)
         VALUES (?1, ?2, ?3)",
        params![matter_entity_id, normalized, now_ms as i64],
    )?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::schema;
    use crate::store::testutil::scratch;

    const DAY: i64 = 86_400;
    /// 2024-06-01 — mid-year anchors keep +365d in the next calendar
    /// year even across leap boundaries.
    const MID_2024: i64 = 1_704_067_200 + 152 * DAY;

    fn occasion_conn(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        (conn, dir)
    }

    fn seed_matter(conn: &Connection, entity_id: i64, name: &str, date: i64) {
        conn.execute(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
             VALUES (?1, 'matter', 1, 1)",
            params![entity_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matters (entity_id, name, summary, status)
             VALUES (?1, ?2, '', 'active')",
            params![entity_id, name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_members
                 (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
             VALUES (?1, ?1, 'model', 1)",
            params![entity_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages
                 (mail_rowid, mailbox_id, message_id, conversation_id, date_received)
             VALUES (?1, 1, ?2, ?1, ?3)",
            params![entity_id, entity_id * 10, date],
        )
        .unwrap();
    }

    fn tag_rows(conn: &Connection) -> Vec<(i64, String, String)> {
        let mut stmt = conn
            .prepare("SELECT id, name, origin FROM occasion_tags ORDER BY normalized_name")
            .unwrap();
        let mapped = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        mapped.collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn assignment_rows(conn: &Connection) -> Vec<(i64, i64, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT matter_entity_id, occasion_tag_id, source
                   FROM matter_occasion_tags
                  ORDER BY matter_entity_id, occasion_tag_id",
            )
            .unwrap();
        let mapped = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        mapped.collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn tag_id_by_name(conn: &Connection, name: &str) -> i64 {
        conn.query_row(
            "SELECT id FROM occasion_tags WHERE name = ?1",
            [name],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn normalize_strips_accents_case_punctuation_and_collapses() {
        let cases = [
            ("Merci  !", "merci"),
            ("Mérci!!", "merci"),
            ("Rapport-annuel", "rapport annuel"),
            ("  Annual   Report  ", "annual report"),
            ("Rapport (annuel) 2024", "rapport annuel 2024"),
            ("", ""),
            ("!!!", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_tag_name(input), expected, "input {input:?}");
        }
        assert_ne!(normalize_tag_name("tags"), normalize_tag_name("tag"));
    }

    /// The NFKC + casefold pipeline: compatibility twins (fullwidth)
    /// and casefold-only twins (Kelvin sign, long s, sharp s) collapse
    /// to one stored twin, accents still strip.
    #[test]
    fn normalize_folds_compatibility_and_casefold_twins() {
        assert_eq!(
            normalize_tag_name("ＲＡＰＰＯＲＴ"),
            normalize_tag_name("RAPPORT"),
            "fullwidth forms fold to the ascii twin"
        );
        assert_eq!(
            normalize_tag_name("\u{212A}ey note"),
            normalize_tag_name("key note"),
            "the Kelvin sign lowercases to k"
        );
        assert_eq!(
            normalize_tag_name("ſtraße"),
            normalize_tag_name("strasse"),
            "long s and sharp s casefold (ſ→s, ß→ss)"
        );
        assert_eq!(normalize_tag_name("Mérci!!"), "merci");
    }

    /// Lowercasing re-emits combining marks (İ → "i" + combining
    /// dot above); the pipeline strips marks after lowercasing too,
    /// so the mark never reaches the twin — not even as a stray
    /// space.
    #[test]
    fn normalize_strips_marks_reemitted_by_lowercase() {
        assert_eq!(normalize_tag_name("İstanbul rapport"), "istanbul rapport");
    }

    /// The plural fold is comparison-only vocabulary: one trailing
    /// 's'/'x' then one trailing 'e' from the final word, each strip
    /// gated on the word keeping >= 3 chars.
    #[test]
    fn plural_fold_strips_one_tail_per_step() {
        let cases = [
            ("taxes", "tax"),
            ("tax", "tax"),
            ("taxe", "tax"),
            ("boxes", "box"),
            ("reports", "report"),
            ("annual reports", "annual report"),
            ("annual report", "annual report"),
            ("bras", "bra"),
            ("ax", "ax"),
            ("bee", "bee"),
            ("idee", "ide"),
            ("", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(plural_fold(input), expected, "input {input:?}");
        }
        assert!(near_similarity("taxes", "tax") >= NEAR_DUP_RATIO);
        assert!(near_similarity("annual reports", "annual report") >= NEAR_DUP_RATIO);
        assert!(near_similarity("estate transfer", "annual report") < NEAR_DUP_RATIO);
    }

    /// The stoplist holds "news" apart from "new": folding would
    /// collide two unrelated words, so the pair stays below the
    /// attach bar with no fold bridge.
    #[test]
    fn plural_fold_stoplist_holds_news_apart_from_new() {
        assert_eq!(plural_fold("news"), "news");
        assert_eq!(plural_fold("news report"), "news report");
        assert!(near_similarity("news report", "new report") < NEAR_DUP_RATIO);
        assert!(near_similarity("news", "new") < NEAR_DUP_RATIO);
    }

    #[test]
    fn create_refuses_a_normalized_twin() {
        let (conn, dir) = occasion_conn("twin-refuse");
        create_occasion_tag(&conn, "Merci", 1_000).unwrap();
        let fixed = |result: rusqlite::Result<i64>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            fixed(create_occasion_tag(&conn, "mérci!!", 1_100)),
            "occasion tag already exists"
        );
        assert_eq!(
            fixed(create_occasion_tag(&conn, "   ", 1_200)),
            "occasion tag name is empty"
        );
        assert_eq!(tag_rows(&conn).len(), 1);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The name cap on the NORMALIZED form: 200 chars store, 201
    /// refuse with a fixed string and nothing written — create and
    /// rename alike — and the detector skips a group whose stem
    /// exceeds the cap rather than truncate it.
    #[test]
    fn name_cap_rejects_over_long_names_and_skips_stems() {
        let (conn, dir) = occasion_conn("name-cap");
        let chars_200 = "a".repeat(200);
        let chars_201 = "a".repeat(201);
        let fixed = |result: rusqlite::Result<i64>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            fixed(create_occasion_tag(&conn, &chars_201, 1_000)),
            "occasion tag name is too long"
        );
        assert_eq!(tag_rows(&conn).len(), 0, "nothing written");
        let capped = create_occasion_tag(&conn, &chars_200, 1_100).unwrap();

        let rename_fixed = |result: rusqlite::Result<()>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            rename_fixed(rename_occasion_tag(&conn, capped, &chars_201, 1_200)),
            "occasion tag name is too long"
        );

        let long_stem = format!("{} {}", "b".repeat(210), "series");
        seed_matter(&conn, 9401, &long_stem, MID_2024);
        seed_matter(&conn, 9402, &long_stem, MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "an over-long stem cannot be stored — the group skips"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The cap counts normalized CHARS, not bytes: 200 multibyte
    /// 'é' (400 input bytes) normalize to 200 'e' chars and store;
    /// 201 chars refuse.
    #[test]
    fn name_cap_counts_normalized_chars_not_bytes() {
        let (conn, dir) = occasion_conn("name-cap-multibyte");
        let exact = "é".repeat(200);
        let over = "é".repeat(201);
        assert_eq!(normalize_tag_name(&exact).chars().count(), 200);
        create_occasion_tag(&conn, &exact, 1_000).unwrap();

        let fixed = |result: rusqlite::Result<i64>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            fixed(create_occasion_tag(&conn, &over, 1_100)),
            "occasion tag name is too long"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detector_mints_yearly_series_and_is_idempotent() {
        let (conn, dir) = occasion_conn("detect-yearly");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (1, 2),
            "one mint, both matters attached"
        );
        assert_eq!(
            tag_rows(&conn),
            vec![(
                tag_id_by_name(&conn, "Annual report"),
                "Annual report".to_string(),
                "auto".to_string()
            )],
            "display name drops the year"
        );
        let tag = tag_id_by_name(&conn, "Annual report");
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "auto".to_string()),
                (9002, tag, "auto".to_string()),
            ]
        );

        let again = detect_occasions(&conn, 9_500).unwrap();
        assert_eq!(
            (again.minted, again.attached),
            (0, 0),
            "second pass writes nothing"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 60 days apart crosses New Year's yet fails the yearly window;
    /// 730 days apart is biennial; a single 730-day gap rejects the
    /// whole three-matter group.
    #[test]
    fn detector_rejects_non_yearly_gap_shapes() {
        let (conn, dir) = occasion_conn("detect-gaps");
        let dec_2024 = 1_704_067_200 + 335 * DAY;
        seed_matter(&conn, 9101, "Annual report 2024", dec_2024);
        seed_matter(&conn, 9102, "Annual report 2025", dec_2024 + 60 * DAY);
        assert_eq!(detect_occasions(&conn, 9_000).unwrap().minted, 0);
        assert_eq!(tag_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        let (conn, dir) = occasion_conn("detect-biennial");
        let mid_2023 = MID_2024 - 366 * DAY;
        seed_matter(&conn, 9111, "Annual report 2023", mid_2023);
        seed_matter(&conn, 9112, "Annual report 2025", mid_2023 + 730 * DAY);
        assert_eq!(detect_occasions(&conn, 9_000).unwrap().minted, 0);
        assert_eq!(tag_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        let (conn, dir) = occasion_conn("detect-one-bad-gap");
        seed_matter(&conn, 9121, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9122, "Annual report 2025", MID_2024 + 365 * DAY);
        seed_matter(
            &conn,
            9123,
            "Annual report 2027",
            MID_2024 + 365 * DAY + 730 * DAY,
        );
        assert_eq!(detect_occasions(&conn, 9_000).unwrap().minted, 0);
        assert_eq!(tag_rows(&conn).len(), 0);
        assert_eq!(assignment_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detector_ignores_single_matters_and_distinct_stems() {
        let (conn, dir) = occasion_conn("detect-no-group");
        seed_matter(&conn, 9201, "Annual report 2024", MID_2024);
        assert_eq!(detect_occasions(&conn, 9_000).unwrap().minted, 0);

        seed_matter(&conn, 9202, "Yearly report 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "similar names, different stems — no group"
        );
        assert_eq!(tag_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mint_guard_attaches_existing_user_tag_without_minting() {
        let (conn, dir) = occasion_conn("guard-exact");
        let existing = create_occasion_tag(&conn, "Annual report", 1_000).unwrap();
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!((counts.minted, counts.attached), (0, 2));
        assert_eq!(
            tag_rows(&conn),
            vec![(existing, "Annual report".to_string(), "user".to_string())],
            "no mint, origin stays user"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// "annual reports" vs "annual report": ratio 13/14 ≈ 0.93 ≥ 0.92
    /// — the near-dup guard attaches the existing plural tag.
    #[test]
    fn mint_guard_attaches_near_dup_plural() {
        let (conn, dir) = occasion_conn("guard-near-dup");
        let existing = create_occasion_tag(&conn, "Annual reports", 1_000).unwrap();
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 2),
            "ratio {:.3} attaches the closest tag",
            similarity("annual reports", "annual report")
        );
        assert_eq!(tag_rows(&conn).len(), 1);
        assert_eq!(tag_rows(&conn)[0].0, existing);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The fold carries the attach bar where the raw ratio cannot:
    /// ratio("taxes","tax") sits far below 0.92, the plural-folded
    /// forms match exactly — the detector attaches the existing tag
    /// instead of minting a visible duplicate, and the suggestion
    /// surface shares the fold.
    #[test]
    fn mint_guard_folds_plurals_before_the_ratio() {
        let (conn, dir) = occasion_conn("guard-plural-fold");
        let existing = create_occasion_tag(&conn, "Taxes", 1_000).unwrap();
        seed_matter(&conn, 9001, "Tax 2024", MID_2024);
        seed_matter(&conn, 9002, "Tax 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 2),
            "raw ratio {:.3} — the fold carries the attach",
            similarity("taxes", "tax")
        );
        assert_eq!(tag_rows(&conn).len(), 1);
        assert_eq!(tag_rows(&conn)[0].0, existing);

        assert_eq!(
            occasion_tag_suggestions(&conn, "Tax").unwrap(),
            vec![OccasionTag {
                id: existing,
                name: "Taxes".to_string(),
                origin: "user".to_string(),
            }],
            "the suggestion surface shares the fold"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The fold's reach is the FINAL word only — "sal report" vs
    /// "sale report" share an identical (so fold-colliding) final
    /// word, but the head-word difference holds the ratio at
    /// 10/11 ≈ 0.909 < 0.92 and the pair stays two series. The
    /// fold never bridges head words.
    #[test]
    fn fold_reach_stops_at_distinct_head_words() {
        let (conn, dir) = occasion_conn("fold-overreach");
        let mid_2023 = MID_2024 - 366 * DAY;
        seed_matter(&conn, 9501, "Sale report 2023", mid_2023);
        seed_matter(&conn, 9502, "Sale report 2024", MID_2024);
        seed_matter(&conn, 9503, "Sal report 2024", MID_2024);
        seed_matter(&conn, 9504, "Sal report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (2, 4),
            "near_similarity {:.4} sits under the attach bar — no consolidation",
            near_similarity("sal report", "sale report")
        );
        let sal = tag_id_by_name(&conn, "Sal report");
        let sale = tag_id_by_name(&conn, "Sale report");
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9501, sale, "auto".to_string()),
                (9502, sale, "auto".to_string()),
                (9503, sal, "auto".to_string()),
                (9504, sal, "auto".to_string()),
            ],
            "each series keeps its own tag — no cross-attachment"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mint_guard_mints_when_nothing_is_close() {
        let (conn, dir) = occasion_conn("guard-mint");
        create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(counts.minted, 1);
        assert_eq!(tag_rows(&conn).len(), 2);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_updates_twin_flips_origin_and_refuses_clashes() {
        let (conn, dir) = occasion_conn("rename");
        let tag = create_occasion_tag(&conn, "Rapport annuel", 1_000).unwrap();

        rename_occasion_tag(&conn, tag, "Annual report", 2_000).unwrap();
        assert_eq!(
            tag_rows(&conn),
            vec![(tag, "Annual report".to_string(), "user".to_string())]
        );

        let other = create_occasion_tag(&conn, "Estate transfer", 2_100).unwrap();
        let fixed = |result: rusqlite::Result<()>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other_result => panic!("unexpected outcome: {other_result:?}"),
        };
        assert_eq!(
            fixed(rename_occasion_tag(&conn, other, "annual  report!!", 2_200)),
            "occasion tag already exists",
            "the twin clashes with the renamed tag"
        );
        assert_eq!(
            fixed(rename_occasion_tag(&conn, tag, "?!", 2_300)),
            "occasion tag name is empty"
        );
        assert_eq!(
            fixed(rename_occasion_tag(&conn, 4_242, "Whatever", 2_400)),
            "occasion tag not found"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn suggestions_return_near_matches_excluding_exact() {
        let (conn, dir) = occasion_conn("suggest");
        create_occasion_tag(&conn, "Annual reports", 1_000).unwrap();
        create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();

        let near = occasion_tag_suggestions(&conn, "Annual report").unwrap();
        assert_eq!(
            near,
            vec![OccasionTag {
                id: tag_id_by_name(&conn, "Annual reports"),
                name: "Annual reports".to_string(),
                origin: "user".to_string(),
            }],
            "the plural tag is close enough, the unrelated one is not"
        );
        assert_eq!(
            occasion_tag_suggestions(&conn, "Annual Reports").unwrap(),
            Vec::<OccasionTag>::new(),
            "the exact normalized match never suggests itself"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The suggestion door is capped: a normalized input over
    /// MAX_TAG_NAME_CHARS returns an empty vec — no unbounded
    /// Levenshtein against a novel over-long name, and no error —
    /// while in-cap input keeps its suggestions.
    #[test]
    fn suggestions_capped_at_the_name_cap() {
        let (conn, dir) = occasion_conn("suggest-cap");
        create_occasion_tag(&conn, "Annual reports", 1_000).unwrap();
        let over_long = format!("{} series", "a".repeat(210));
        assert_eq!(
            occasion_tag_suggestions(&conn, &over_long).unwrap(),
            Vec::<OccasionTag>::new()
        );
        assert_eq!(
            occasion_tag_suggestions(&conn, "Annual report")
                .unwrap()
                .len(),
            1,
            "the door stays open for in-cap input"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn delete_removes_tag_and_assignments() {
        let (conn, dir) = occasion_conn("delete");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");
        assert_eq!(assignment_rows(&conn).len(), 2);

        delete_occasion_tag(&conn, tag, 10_000).unwrap();
        assert_eq!(tag_rows(&conn).len(), 0);
        assert_eq!(assignment_rows(&conn).len(), 0);

        let fixed = |result: rusqlite::Result<()>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            fixed(delete_occasion_tag(&conn, tag, 10_500)),
            "occasion tag not found"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn suppression_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM occasion_suppressions", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn suppressed_name_rows(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT normalized_name FROM occasion_suppressions ORDER BY normalized_name")
            .unwrap();
        let mapped = stmt.query_map([], |r| r.get(0)).unwrap();
        mapped.collect::<Result<Vec<_>, _>>().unwrap()
    }

    /// The suppression law end to end: a deleted auto tag never
    /// resurrects, and re-creating the name un-suppresses it so the
    /// detector can attach again.
    #[test]
    fn delete_suppresses_and_recreate_unsuppresses() {
        let (conn, dir) = occasion_conn("suppress");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        delete_occasion_tag(&conn, tag, 10_000).unwrap();
        assert_eq!(suppression_count(&conn), 1);

        let counts = detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "the suppressed group is skipped entirely"
        );
        assert_eq!(tag_rows(&conn).len(), 0);
        assert_eq!(assignment_rows(&conn).len(), 0);

        create_occasion_tag(&conn, "Annual report", 12_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            0,
            "re-creating the name deletes the suppression"
        );
        let counts = detect_occasions(&conn, 13_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 2),
            "the exact normalized match attaches the re-created tag"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Deleting a near-duplicate is cleanup, not rejection: while a
    /// fold-similar tag survives, no suppression lands and the
    /// detector still attaches the stem onto the survivor; once the
    /// series' last home is gone, the delete suppresses as before.
    #[test]
    fn delete_of_a_near_twin_writes_no_suppression() {
        let (conn, dir) = occasion_conn("delete-twin");
        let a = create_occasion_tag(&conn, "Annual report", 1_000).unwrap();
        let b = create_occasion_tag(&conn, "Annual reports", 1_100).unwrap();
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        delete_occasion_tag(&conn, b, 2_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            0,
            "the twin keeps the series home"
        );

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 2),
            "the stem still lands on the surviving twin"
        );
        assert_eq!(tag_rows(&conn).len(), 1);
        assert_eq!(tag_rows(&conn)[0].0, a);

        delete_occasion_tag(&conn, a, 3_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            1,
            "the series' last home is gone — the stem suppresses"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The twin-guard hole: deleting near-twin A (B survives, no
    /// suppression) then B (no survivor) must suppress the WHOLE fold
    /// family — B's name and A's — or the next detect resurrects the
    /// series by re-minting A's name.
    #[test]
    fn deleting_both_twins_suppresses_the_whole_fold_family() {
        let (conn, dir) = occasion_conn("delete-twin-family");
        let a = create_occasion_tag(&conn, "Annual report", 1_000).unwrap();
        let b = create_occasion_tag(&conn, "Annual reports", 1_100).unwrap();
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        delete_occasion_tag(&conn, a, 2_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            0,
            "the surviving twin keeps the series home — no suppression"
        );

        delete_occasion_tag(&conn, b, 3_000).unwrap();
        assert_eq!(
            suppressed_name_rows(&conn),
            vec!["annual report".to_string(), "annual reports".to_string()],
            "the last-home delete suppresses the deleted name AND its fold twin"
        );

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "the family cannot resurrect — no tag minted"
        );
        assert_eq!(tag_rows(&conn).len(), 0);
        assert_eq!(assignment_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The suppression read is fold-symmetric: a no-survivor delete
    /// of a fold-stable name ("tax" is its own fold twin)
    /// suppresses the literal stem only, yet a qualifying group
    /// under the family's plural ("taxes") must not re-mint —
    /// the suppressed check tests the stem OR its plural fold.
    /// "note"/"notes" exercises the same door on a stem whose fold
    /// differs from itself.
    #[test]
    fn suppression_covers_the_stems_plural_fold_twin() {
        let (conn, dir) = occasion_conn("suppress-fold-twin");
        let tax = create_occasion_tag(&conn, "Tax", 1_000).unwrap();
        delete_occasion_tag(&conn, tax, 2_000).unwrap();
        assert_eq!(
            suppressed_name_rows(&conn),
            vec!["tax".to_string()],
            "fold-stable name — the family is the literal stem alone"
        );
        seed_matter(&conn, 9601, "Taxes 2024", MID_2024);
        seed_matter(&conn, 9602, "Taxes 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "plural_fold(taxes) = tax is suppressed — no re-mint through the fold"
        );
        assert_eq!(tag_rows(&conn).len(), 0);
        assert_eq!(assignment_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        let (conn, dir) = occasion_conn("suppress-fold-twin-note");
        let note = create_occasion_tag(&conn, "Note", 1_000).unwrap();
        delete_occasion_tag(&conn, note, 2_000).unwrap();
        seed_matter(&conn, 9611, "Notes 2024", MID_2024);
        seed_matter(&conn, 9612, "Notes 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "plural_fold(notes) = note is suppressed — the symmetric direction"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Suppression precision: a suppressed fold family blocks only
    /// itself — an unrelated qualifying stem still mints while the
    /// family stays dead.
    #[test]
    fn suppression_blocks_only_its_family() {
        let (conn, dir) = occasion_conn("suppress-precision");
        let tax = create_occasion_tag(&conn, "Tax", 1_000).unwrap();
        delete_occasion_tag(&conn, tax, 2_000).unwrap();
        assert_eq!(suppressed_name_rows(&conn), vec!["tax".to_string()]);

        seed_matter(&conn, 9801, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9802, "Annual report 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (1, 2),
            "the fold-symmetric suppression blocks the tax family, nothing else"
        );
        assert_eq!(
            tag_rows(&conn),
            vec![(
                tag_id_by_name(&conn, "Annual report"),
                "Annual report".to_string(),
                "auto".to_string()
            )]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// AUTO-origin survivor variant: the detector mints the auto tag,
    /// the user creates a near-twin, the user deletes the auto one —
    /// the survivor keeps the series so no suppression lands, and the
    /// next detect consolidates the attachments onto the survivor
    /// through the fold.
    #[test]
    fn deleting_an_auto_tag_with_a_user_twin_consolidates_onto_the_survivor() {
        let (conn, dir) = occasion_conn("delete-auto-twin");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let auto_tag = tag_id_by_name(&conn, "Annual report");
        let survivor = create_occasion_tag(&conn, "Annual reports", 10_000).unwrap();

        delete_occasion_tag(&conn, auto_tag, 11_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            0,
            "the user twin keeps the series home"
        );
        assert_eq!(
            assignment_rows(&conn).len(),
            0,
            "the auto tag's assignments went with it"
        );

        let counts = detect_occasions(&conn, 12_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 2),
            "the stem lands on the survivor through the fold — no fresh mint"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, survivor, "auto".to_string()),
                (9002, survivor, "auto".to_string()),
            ],
            "the attachments consolidate onto the survivor"
        );
        assert_eq!(suppression_count(&conn), 0, "no suppression rows");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A cosmetic rename (same normalized twin) suppresses nothing:
    /// the renamed tag keeps its attachment through detect.
    #[test]
    fn rename_does_not_suppress_the_renamed_tag() {
        let (conn, dir) = occasion_conn("rename-no-suppress");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        rename_occasion_tag(&conn, tag, "Annual Report!!", 10_000).unwrap();
        assert_eq!(suppression_count(&conn), 0);

        detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(tag_rows(&conn).len(), 1);
        assert_eq!(
            assignment_rows(&conn).len(),
            2,
            "the renamed tag keeps surviving with its attachment"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The reconcile law: a group that stops qualifying loses its
    /// auto assignments on the next pass, while a user-source
    /// assignment on a departing matter survives the prune.
    #[test]
    fn detector_prunes_split_groups_but_spares_user_rows() {
        let (conn, dir) = occasion_conn("prune-split");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");
        assert_eq!(assignment_rows(&conn).len(), 2);

        conn.execute(
            "UPDATE matters SET name = 'Quarterly report 2025' WHERE entity_id = 9002",
            [],
        )
        .unwrap();
        let counts = detect_occasions(&conn, 10_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 0),
            "the split group qualifies no more"
        );
        assert_eq!(
            assignment_rows(&conn).len(),
            0,
            "stale auto rows are pruned"
        );
        assert_eq!(tag_rows(&conn).len(), 1, "the tag row itself stays");

        conn.execute(
            "UPDATE matters SET name = 'Annual report 2025' WHERE entity_id = 9002",
            [],
        )
        .unwrap();
        detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(assignment_rows(&conn).len(), 2);
        assign_occasion_tag(&conn, 9002, tag).unwrap();
        conn.execute(
            "UPDATE matters SET name = 'Estate transfer 2025' WHERE entity_id = 9002",
            [],
        )
        .unwrap();
        let counts = detect_occasions(&conn, 12_000).unwrap();
        assert_eq!((counts.minted, counts.attached), (0, 0));
        assert_eq!(
            assignment_rows(&conn),
            vec![(9002, tag, "user".to_string())],
            "the prune touches only source='auto'"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The correction seam: assign flips a pair to authored 'user'
    /// (outranking the auto source), unassign removes any source and
    /// authors a pair suppression so the detector never resurrects
    /// the pair as auto (user outranks everything), both refuse with
    /// fixed strings, and the detector never overwrites the user row.
    #[test]
    fn assign_and_unassign_shape_the_pair_source() {
        let (conn, dir) = occasion_conn("assign-unassign");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        assign_occasion_tag(&conn, 9001, tag).unwrap();
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "user".to_string()),
                (9002, tag, "auto".to_string()),
            ],
            "a user attach outranks the auto source on the pair"
        );
        assign_occasion_tag(&conn, 9001, tag).unwrap();

        unassign_occasion_tag(&conn, 9002, tag, 10_000).unwrap();
        assert_eq!(
            assignment_rows(&conn),
            vec![(9001, tag, "user".to_string())]
        );

        let fixed = |result: rusqlite::Result<()>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            fixed(assign_occasion_tag(&conn, 9001, 4_242)),
            "occasion tag not found"
        );
        assert_eq!(
            fixed(unassign_occasion_tag(&conn, 9002, tag, 10_500)),
            "occasion assignment not found"
        );

        let counts = detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 0),
            "the suppressed pair is never auto-attached"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![(9001, tag, "user".to_string())],
            "the unassigned pair stays unassigned — user outranks the detector"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn pair_suppression_rows(conn: &Connection) -> Vec<(i64, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT matter_entity_id, tag_normalized_name
                   FROM occasion_pair_suppressions
                  ORDER BY matter_entity_id, tag_normalized_name",
            )
            .unwrap();
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        mapped.collect::<Result<Vec<_>, _>>().unwrap()
    }

    /// The pair-suppression law: unassign authors a name-keyed
    /// suppression the detector honors (a planted auto row for a
    /// suppressed pair is pruned, never resurrected), and assign
    /// clears it by the tag's current name — the pair lands back as
    /// user-source and survives the prune.
    #[test]
    fn pair_suppressions_make_unassign_durable_and_assign_outranks() {
        let (conn, dir) = occasion_conn("pair-suppress");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        unassign_occasion_tag(&conn, 9001, tag, 10_000).unwrap();
        assert_eq!(
            pair_suppression_rows(&conn),
            vec![(9001, "annual report".to_string())],
            "the suppression carries the tag's current normalized name"
        );

        conn.execute(
            "INSERT INTO matter_occasion_tags (matter_entity_id, occasion_tag_id, source)
              VALUES (9001, ?1, 'auto')",
            params![tag],
        )
        .unwrap();
        let counts = detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 1),
            "the planted row is not in the desired set, so the prune takes it"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![(9002, tag, "auto".to_string())],
            "the suppressed pair's row is pruned, the live pair keeps its row"
        );

        assign_occasion_tag(&conn, 9001, tag).unwrap();
        assert_eq!(
            pair_suppression_rows(&conn),
            Vec::<(i64, String)>::new(),
            "assign clears by the current name — it outranks a past unassign"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "user".to_string()),
                (9002, tag, "auto".to_string()),
            ]
        );
        let counts = detect_occasions(&conn, 12_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 0),
            "the reassigned pair survives the prune as user-source"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A user's detach survives a rename: the pair suppression
    /// follows the tag object to its new name, so a later detect
    /// member-matches the group onto the renamed tag WITHOUT
    /// re-attaching the detached matter. An explicit assign
    /// re-attaches as user and clears the re-keyed suppression.
    #[test]
    fn rename_rekeys_the_detach_to_the_new_name() {
        let (conn, dir) = occasion_conn("pair-rename");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        unassign_occasion_tag(&conn, 9001, tag, 10_000).unwrap();
        rename_occasion_tag(&conn, tag, "Yearly report", 11_000).unwrap();
        assert_eq!(
            pair_suppression_rows(&conn),
            vec![(9001, "yearly report".to_string())],
            "the detach follows the tag object to its renamed label"
        );

        // Re-creating the abandoned name clears the rename's NAME
        // tombstone (the user outranks it), yet membership outranks
        // the name path: the renamed tag's surviving member (9002)
        // claims the stem — no mint, the re-created name twin keeps
        // no detector rows, and the detached matter (9001) stays
        // detached.
        let recreated = create_occasion_tag(&conn, "Annual report", 12_000).unwrap();
        assert_ne!(recreated, tag);
        let counts = detect_occasions(&conn, 13_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 0),
            "membership pulls the group onto the renamed tag — no mint, no resurrect of the detach"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![(9002, tag, "user".to_string())],
            "the renamed tag claims the stem; the detached matter stays out"
        );

        assign_occasion_tag(&conn, 9001, tag).unwrap();
        assert!(
            pair_suppression_rows(&conn).is_empty(),
            "assign clears the re-keyed suppression by the current name"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "user".to_string()),
                (9002, tag, "user".to_string()),
            ],
            "the explicit assign re-attaches the matter as user"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A ghost pair row — keyed by a name whose tag was deleted —
    /// must not wedge a rename onto that name: the re-key replaces
    /// the ghost, keeping the live detach.
    #[test]
    fn rename_replaces_a_ghost_pair_row_on_the_taken_name() {
        let (conn, dir) = occasion_conn("pair-rekey-ghost");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        let doomed = create_occasion_tag(&conn, "Merci", 10_000).unwrap();
        assign_occasion_tag(&conn, 9002, doomed).unwrap();
        unassign_occasion_tag(&conn, 9002, doomed, 11_000).unwrap();
        conn.execute("DELETE FROM occasion_tags WHERE id = ?1", params![doomed])
            .unwrap();
        unassign_occasion_tag(&conn, 9002, tag, 11_500).unwrap();
        let mut rows = pair_suppression_rows(&conn);
        rows.sort();
        assert_eq!(
            rows,
            vec![
                (9002, "annual report".to_string()),
                (9002, "merci".to_string()),
            ],
            "a live detach and a ghost row keyed by the name being taken"
        );

        rename_occasion_tag(&conn, tag, "Merci", 12_000).unwrap();
        assert_eq!(
            pair_suppression_rows(&conn),
            vec![(9002, "merci".to_string())],
            "the re-key replaces the ghost with the live detach — the rename does not wedge"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A dangling pair — its tag row deleted — still unassigns: the
    /// name fetch precedes the delete, so the pair row goes and no
    /// suppression is written.
    #[test]
    fn unassign_removes_a_dangling_pair_without_suppression() {
        let (conn, dir) = occasion_conn("unassign-dangling");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        let tag = create_occasion_tag(&conn, "Merci", 1_000).unwrap();
        assign_occasion_tag(&conn, 9001, tag).unwrap();
        conn.execute("DELETE FROM occasion_tags WHERE id = ?1", params![tag])
            .unwrap();
        unassign_occasion_tag(&conn, 9001, tag, 10_000).unwrap();
        assert_eq!(
            assignment_rows(&conn),
            Vec::<(i64, i64, String)>::new(),
            "the dangling pair is gone"
        );
        assert_eq!(
            pair_suppression_rows(&conn),
            Vec::<(i64, String)>::new(),
            "the tag is gone — nothing to suppress"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The rename law end to end: the abandoned name is suppressed
    /// (no duplicate mint beside the renamed tag), the tag's
    /// assignments flip to user-source, and the prune never strips
    /// them.
    #[test]
    fn rename_suppresses_abandoned_name_and_flips_assignment_sources() {
        let (conn, dir) = occasion_conn("rename-suppress-old");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        rename_occasion_tag(&conn, tag, "Yearly report", 10_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            1,
            "the abandoned name is suppressed"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "user".to_string()),
                (9002, tag, "user".to_string()),
            ],
            "user investment covers the whole tag"
        );

        let counts = detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 0),
            "the abandoned stem never mints; the renamed tag's rows are authored"
        );
        assert_eq!(
            tag_rows(&conn).len(),
            1,
            "no duplicate tag minted beside the renamed one"
        );

        conn.execute(
            "UPDATE matters SET name = 'Quarterly report 2025' WHERE entity_id = 9002",
            [],
        )
        .unwrap();
        detect_occasions(&conn, 12_000).unwrap();
        assert_eq!(
            assignment_rows(&conn).len(),
            2,
            "prune-proof: the renamed tag's rows are user-source"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The undeletable-chain regression: delete-auto-X, create-Y,
    /// rename-Y-onto-X, delete-X — every step succeeds, with the
    /// rename clearing X's suppression and claiming the name.
    #[test]
    fn rename_onto_deleted_name_keeps_the_tag_deletable() {
        let (conn, dir) = occasion_conn("rename-onto-deleted");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let x = tag_id_by_name(&conn, "Annual report");

        delete_occasion_tag(&conn, x, 10_000).unwrap();
        assert_eq!(suppression_count(&conn), 1);

        let y = create_occasion_tag(&conn, "Estate transfer", 11_000).unwrap();
        rename_occasion_tag(&conn, y, "Annual report", 12_000).unwrap();
        assert_eq!(
            suppression_count(&conn),
            1,
            "X is un-suppressed; the name Y abandoned takes its place"
        );

        delete_occasion_tag(&conn, y, 13_000).unwrap();
        assert_eq!(tag_rows(&conn).len(), 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Rename back A->B->A: one tag throughout, attachments intact
    /// and user-source, A un-suppressed (B stays suppressed), and
    /// the detector resolves A's group onto the surviving tag.
    #[test]
    fn rename_back_keeps_one_tag_and_unsuppresses_the_name() {
        let (conn, dir) = occasion_conn("rename-back");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        rename_occasion_tag(&conn, tag, "Yearly report", 10_000).unwrap();
        rename_occasion_tag(&conn, tag, "Annual report", 11_000).unwrap();

        assert_eq!(tag_rows(&conn).len(), 1, "one tag across the round trip");
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "user".to_string()),
                (9002, tag, "user".to_string()),
            ],
            "attachments intact across the round trip"
        );
        let suppressed: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT normalized_name FROM occasion_suppressions ORDER BY normalized_name",
                )
                .unwrap();
            let mapped = stmt.query_map([], |r| r.get(0)).unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            suppressed,
            vec!["yearly report".to_string()],
            "A is un-suppressed; B stays suppressed"
        );

        let counts = detect_occasions(&conn, 12_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 0),
            "A's group resolves onto the surviving tag without a mint"
        );
        assert_eq!(tag_rows(&conn).len(), 1);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The identity law end to end: rename "annual report" →
    /// "yearly summary" (assignments flip user, tombstone on the
    /// abandoned name), then a next-year "Annual report 2027" matter
    /// — the group attaches to the RENAMED tag by membership (the
    /// member stems still say "annual report"), no tag minted, the
    /// tombstone row surviving. The renamed name sits far below the
    /// attach bar, so only membership can carry the attach.
    #[test]
    fn renamed_tag_gathers_next_year_by_membership() {
        let (conn, dir) = occasion_conn("rename-member-match");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        seed_matter(&conn, 9003, "Annual report 2026", MID_2024 + 730 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");

        rename_occasion_tag(&conn, tag, "Yearly summary", 10_000).unwrap();
        assert_eq!(
            suppressed_name_rows(&conn),
            vec!["annual report".to_string()],
            "the abandoned name is tombstoned"
        );
        assert!(
            near_similarity("yearly summary", "annual report") < NEAR_DUP_RATIO,
            "the rename test must not pass via name similarity"
        );

        seed_matter(&conn, 9004, "Annual report 2027", MID_2024 + 1_095 * DAY);
        let counts = detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 1, 0),
            "membership attaches the 2027 matter to the renamed tag — no mint"
        );
        assert_eq!(
            tag_rows(&conn),
            vec![(tag, "Yearly summary".to_string(), "user".to_string())],
            "no new tag minted beside the renamed one"
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9001, tag, "user".to_string()),
                (9002, tag, "user".to_string()),
                (9003, tag, "user".to_string()),
                (9004, tag, "auto".to_string()),
            ],
            "the next-year matter attaches to the renamed tag as auto"
        );
        assert_eq!(
            suppressed_name_rows(&conn),
            vec!["annual report".to_string()],
            "the abandoned-name tombstone stays"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// User-assigned membership counts: a manually attached matter's
    /// stem lets its tag claim a NEW group under an unrelated name —
    /// the tag never resembles the stem, only its member does.
    #[test]
    fn user_assigned_member_claims_a_new_group_for_its_tag() {
        let (conn, dir) = occasion_conn("member-user-claim");
        seed_matter(&conn, 9101, "Annual report 2024", MID_2024);
        let tag = create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();
        assign_occasion_tag(&conn, 9101, tag).unwrap();
        seed_matter(&conn, 9102, "Annual report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 1, 0),
            "the member's stem claims the group — no mint under the tag's own name"
        );
        assert_eq!(
            tag_rows(&conn),
            vec![(tag, "Estate transfer".to_string(), "user".to_string())]
        );
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9101, tag, "user".to_string()),
                (9102, tag, "auto".to_string()),
            ]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Membership ranking: most matching members wins even against a
    /// lower tag id, and a forced tie resolves to the lowest id —
    /// deterministic either way.
    #[test]
    fn member_match_ranks_most_members_then_lowest_id() {
        let (conn, dir) = occasion_conn("member-rank-count");
        seed_matter(&conn, 9201, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9202, "Annual report 2025", MID_2024 + 365 * DAY);
        seed_matter(&conn, 9203, "Annual report 2026", MID_2024 + 730 * DAY);
        let low = create_occasion_tag(&conn, "Alpha series", 1_000).unwrap();
        let high = create_occasion_tag(&conn, "Beta series", 1_100).unwrap();
        assert!(low < high);
        assign_occasion_tag(&conn, 9201, low).unwrap();
        assign_occasion_tag(&conn, 9202, high).unwrap();
        assign_occasion_tag(&conn, 9203, high).unwrap();

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!((counts.minted, counts.attached, counts.pruned), (0, 1, 0));
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9201, low, "user".to_string()),
                (9201, high, "auto".to_string()),
                (9202, high, "user".to_string()),
                (9203, high, "user".to_string()),
            ],
            "two matching members beat the lower-id tag's one"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        let (conn, dir) = occasion_conn("member-rank-tie");
        seed_matter(&conn, 9211, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9212, "Annual report 2025", MID_2024 + 365 * DAY);
        let first = create_occasion_tag(&conn, "Alpha series", 1_000).unwrap();
        let second = create_occasion_tag(&conn, "Beta series", 1_100).unwrap();
        assert!(first < second);
        assign_occasion_tag(&conn, 9211, first).unwrap();
        assign_occasion_tag(&conn, 9212, second).unwrap();

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!((counts.minted, counts.attached, counts.pruned), (0, 1, 0));
        assert_eq!(
            assignment_rows(&conn),
            vec![
                (9211, first, "user".to_string()),
                (9212, first, "auto".to_string()),
                (9212, second, "user".to_string()),
            ],
            "a forced tie keeps the lowest tag id"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The membership quorum: a tag claims a group only with ≥2
    /// matching members or a strict majority of its total members.
    /// One stray matching member in a 10-member tag is a misfiling
    /// — the group falls through to the name path and mints; two
    /// matching members claim; a sole-member tag whose member
    /// matches IS the series and claims by majority.
    #[test]
    fn membership_claims_only_at_a_quorum() {
        let (conn, dir) = occasion_conn("quorum-stray");
        let big = create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();
        seed_matter(&conn, 9701, "Annual report 2024", MID_2024);
        assign_occasion_tag(&conn, 9701, big).unwrap();
        for i in 0..9 {
            let entity = 9710 + i;
            seed_matter(&conn, entity, &format!("Filler {i} 2024"), MID_2024);
            assign_occasion_tag(&conn, entity, big).unwrap();
        }
        seed_matter(&conn, 9702, "Annual report 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (1, 2),
            "1 matching member of 10 — no quorum, the name path mints its own tag"
        );
        let series = tag_id_by_name(&conn, "Annual report");
        assert_ne!(series, big);
        let rows = assignment_rows(&conn);
        assert!(rows.contains(&(9702, series, "auto".to_string())));
        assert!(!rows
            .iter()
            .any(|(matter, tag, _)| *tag == big && *matter == 9702));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        let (conn, dir) = occasion_conn("quorum-two-of-ten");
        let big = create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();
        let mid_2023 = MID_2024 - 366 * DAY;
        seed_matter(&conn, 9721, "Annual report 2023", mid_2023);
        seed_matter(&conn, 9722, "Annual report 2024", MID_2024);
        assign_occasion_tag(&conn, 9721, big).unwrap();
        assign_occasion_tag(&conn, 9722, big).unwrap();
        for i in 0..8 {
            let entity = 9730 + i;
            seed_matter(&conn, entity, &format!("Filler {i} 2024"), MID_2024);
            assign_occasion_tag(&conn, entity, big).unwrap();
        }
        seed_matter(&conn, 9723, "Annual report 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 1, 0),
            "2 matching members of 10 — quorum met, the tag claims without a mint"
        );
        let mut expected: Vec<(i64, i64, String)> = vec![
            (9721, big, "user".to_string()),
            (9722, big, "user".to_string()),
            (9723, big, "auto".to_string()),
        ];
        for i in 0..8 {
            expected.push((9730 + i, big, "user".to_string()));
        }
        assert_eq!(assignment_rows(&conn), expected);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        let (conn, dir) = occasion_conn("quorum-sole-member");
        let sole = create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();
        seed_matter(&conn, 9751, "Annual report 2024", MID_2024);
        assign_occasion_tag(&conn, 9751, sole).unwrap();
        seed_matter(&conn, 9752, "Annual report 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 1, 0),
            "a sole member IS a strict majority — the tag claims its series"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();

        // The exact half: 1 matching member of exactly 2 total —
        // matching*2 == total fails the strict-majority arm at the
        // `<=` boundary, and 1 < 2 fails the count arm, so the tag
        // claims nothing and the name path mints.
        let (conn, dir) = occasion_conn("quorum-one-of-two");
        let pair = create_occasion_tag(&conn, "Estate transfer", 1_000).unwrap();
        seed_matter(&conn, 9761, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9762, "Filler 2024", MID_2024);
        assign_occasion_tag(&conn, 9761, pair).unwrap();
        assign_occasion_tag(&conn, 9762, pair).unwrap();
        seed_matter(&conn, 9763, "Annual report 2025", MID_2024 + 365 * DAY);
        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (1, 2, 0),
            "1 of exactly 2 is no quorum — the group mints its own tag"
        );
        let series = tag_id_by_name(&conn, "Annual report");
        assert_ne!(series, pair);
        let rows = assignment_rows(&conn);
        assert!(!rows
            .iter()
            .any(|(matter, tag, _)| *tag == pair && *matter == 9763));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Delete stays terminal end to end: the delete removes the tag
    /// AND its assignments, so no membership remains to claim the
    /// stem and the name tombstone blocks the mint — a next-year
    /// group with the same stem does not resurrect the series.
    #[test]
    fn deleted_tag_with_next_year_group_does_not_resurrect() {
        let (conn, dir) = occasion_conn("delete-next-year");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);
        detect_occasions(&conn, 9_000).unwrap();
        let tag = tag_id_by_name(&conn, "Annual report");
        delete_occasion_tag(&conn, tag, 10_000).unwrap();

        seed_matter(&conn, 9003, "Annual report 2026", MID_2024 + 730 * DAY);
        let counts = detect_occasions(&conn, 11_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached, counts.pruned),
            (0, 0, 0),
            "no members to claim the stem, the name suppressed — nothing lands"
        );
        assert_eq!(tag_rows(&conn).len(), 0);
        assert_eq!(assignment_rows(&conn).len(), 0);
        assert_eq!(suppression_count(&conn), 1);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Assign validates the matter id: an unknown matter refuses with
    /// a fixed string and writes nothing.
    #[test]
    fn assign_validates_the_matter() {
        let (conn, dir) = occasion_conn("assign-matter");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        let tag = create_occasion_tag(&conn, "Annual report", 1_000).unwrap();

        let fixed = |result: rusqlite::Result<()>| match result {
            Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(
            fixed(assign_occasion_tag(&conn, 4_242_424, tag)),
            "occasion matter not found"
        );
        assert_eq!(assignment_rows(&conn), Vec::<(i64, i64, String)>::new());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two existing tags tying at the same ratio to a detected stem:
    /// the first in normalized-name order wins, deterministically.
    /// Both sit one insert away from "annual report" (ratio 12/13).
    #[test]
    fn near_dup_tie_resolves_to_the_first_candidate() {
        let (conn, dir) = occasion_conn("tie-first");
        let second = create_occasion_tag(&conn, "Annuale report", 1_000).unwrap();
        let first = create_occasion_tag(&conn, "Annual repxort", 1_000).unwrap();
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!(
            (counts.minted, counts.attached),
            (0, 2),
            "ratio {:.3} ties both candidates",
            similarity("annual report", "annual repxort")
        );
        let attached = tag_id_by_name(&conn, "Annual repxort");
        assert_eq!(attached, first);
        assert_ne!(attached, second);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Matter names are model-extracted and may carry control chars;
    /// the display name collapses them like the normalized twin.
    #[test]
    fn display_name_collapses_control_characters() {
        let (conn, dir) = occasion_conn("display-control");
        seed_matter(&conn, 9001, "Annual\nreport 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual\rreport 2025", MID_2024 + 365 * DAY);

        detect_occasions(&conn, 9_000).unwrap();

        let rows = tag_rows(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "Annual report");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Detector determinism guards: the civil-year math and the gap
    /// window edges.
    #[test]
    fn calendar_year_and_gap_edges() {
        assert_eq!(calendar_year(0), 1970);
        assert_eq!(calendar_year(MID_2024), 2024);
        assert_eq!(calendar_year(MID_2024 + 365 * DAY), 2025);
        for (gap, qualifies) in [
            (299, false),
            (300, true),
            (365, true),
            (430, true),
            (431, false),
        ] {
            let (conn, dir) = occasion_conn("gap-edge");
            // Same-year anchor pair fails the year rule, so shift the
            // second matter far enough to change year while keeping
            // the gap under test: anchor at Dec 2, second at +gap.
            let anchor = 1_704_067_200 + 336 * DAY;
            seed_matter(&conn, 9301, "Series 2024", anchor);
            seed_matter(&conn, 9302, "Series 2025", anchor + gap * DAY);
            let minted = detect_occasions(&conn, 9_000).unwrap().minted;
            assert_eq!(minted, u64::from(qualifies), "gap {gap} days");
            drop(conn);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// The rebuild hook's stamp-first law: `stamp_occasions` lands
    /// the derivation stamp in its own committed transaction BEFORE
    /// the detector runs, so the detect's derived rows never exist
    /// on an unstamped store a later open would wipe.
    #[test]
    fn stamp_first_covers_the_rebuild_hooks_detect() {
        let (conn, dir) = occasion_conn("stamp-first");
        seed_matter(&conn, 9001, "Annual report 2024", MID_2024);
        seed_matter(&conn, 9002, "Annual report 2025", MID_2024 + 365 * DAY);

        crate::store::rebuild::stamp_occasions(&conn).unwrap();
        let stamped: Option<String> = conn
            .query_row(
                "SELECT v FROM meta WHERE k = 'derivation.occasions'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(stamped.as_deref(), Some("1"));

        let counts = detect_occasions(&conn, 9_000).unwrap();
        assert_eq!((counts.minted, counts.attached), (1, 2));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
