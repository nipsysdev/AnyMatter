//! Corpus-level deterministic checks over the accepted envelopes: trap
//! integrity, persona bleed, and the diversity floors. Pure — no LLM,
//! no filesystem; every threshold reports its numbers in the verdict
//! detail so a failing run shows why.

use super::compile;
use super::realism;
use super::spec::{BodyEnvelope, EmailJob};
use super::validate::{strip_reply_prefix, term_present, STYLE_TOLERANCE};
use crate::lint::evidence::strict_count_matters;
use crate::lookup::answer_key_gate;
use crate::schema::{EmailClass, Evidence, Persona, World};
use std::collections::{BTreeMap, HashSet};

/// A corpus where 15% of bodies miss their slot is drifting; 85% in
/// band leaves room for a few deliberate outliers without failing runs.
const LENGTH_FLOOR_SHARE: f64 = 0.85;
/// Distinct bigrams over total bigrams in natural prose run ~0.4-0.7;
/// 0.35 flags senders whose mail is one repeated template.
const DISTINCT2_FLOOR: f64 = 0.35;
/// Two same-sender bodies sharing a quarter of their 3-grams read as
/// near-duplicates to a reader, which is what the diversity prompt
/// exists to prevent.
const NN_JACCARD_CAP: f64 = 0.25;
/// A single greeting on more than 60% of personal mail makes the corpus
/// feel machine-stamped even when every other signal varies.
const GREETING_MAX_SHARE: f64 = 0.60;
const GREETING_MIN_DISTINCT: usize = 5;
/// One shared sample 5-gram can be coincidence (common phrasing); two
/// distinct shared phrases — or one verbatim run long enough to be a
/// lifted sentence rather than an idiom — means the other sender
/// echoed the dossier's words.
const BLEED_MIN_SHARED_GRAMS: usize = 2;
const BLEED_LIFTED_TOKENS: usize = 8;
const BLEED_NGRAM_SIZE: usize = 5;
const NN_NGRAM_SIZE: usize = 3;
/// More than this many accepted emails sharing one normalized subject
/// reads like one stamped subject line, not a corpus of distinct mail.
const SUBJECT_ECHO_MAX: usize = 2;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Verdict {
    pub name: &'static str,
    pub pass: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CorpusReport {
    pub trap_leaks: Vec<String>,
    pub persona_bleeds: Vec<String>,
    pub verdicts: Vec<Verdict>,
    pub gate_lines: Vec<String>,
}

impl CorpusReport {
    pub fn ok(&self) -> bool {
        self.trap_leaks.is_empty()
            && self.persona_bleeds.is_empty()
            && self.gate_lines.is_empty()
            && self.verdicts.iter().all(|verdict| verdict.pass)
    }
}

pub fn check(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> CorpusReport {
    CorpusReport {
        trap_leaks: trap_leaks(world, jobs, envelopes),
        persona_bleeds: persona_bleeds(world, jobs, envelopes),
        verdicts: corpus_verdicts(world, jobs, envelopes),
        gate_lines: answer_key_gate(world),
    }
}

/// Every corpus-pass verdict in fixed order: the self-consistency
/// floors, the fairness-law output scan, then the realism conformance
/// yardstick.
fn corpus_verdicts(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<Verdict> {
    let mut verdicts = vec![
        length_fidelity(jobs, envelopes),
        distinct2(jobs, envelopes),
        nn_similarity(jobs, envelopes),
        greeting_variety(jobs, envelopes),
        subject_echo(world, jobs, envelopes),
        strict_evidence_surfaces(world, envelopes),
    ];
    verdicts.extend(realism::check(world, jobs, envelopes));
    verdicts
}

/// Output side of the fairness gate: every name-evidenced member of a
/// strict-count matter must carry one of the matter's evidence
/// surfaces — the full name or its sanctioned short form — in its
/// accepted envelope, so a reader counting the matter can actually
/// find it. Content and chain members are world-authored; their
/// derivability rides the authored note and the thread structure the
/// lint-side gate checks.
fn strict_evidence_surfaces(world: &World, envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let strict = strict_count_matters(&world.queries);
    let emails: BTreeMap<&str, &crate::schema::Email> = world
        .emails
        .iter()
        .map(|email| (email.id.as_str(), email))
        .collect();
    let mut scanned = 0usize;
    let mut offenders = Vec::new();
    for matter in world.matters.iter().filter(|m| strict.contains(&m.id)) {
        let surfaces = crate::expand::skeleton::vocabulary::matter_surfaces(&matter.name);
        let mut seen = HashSet::new();
        for link in &matter.emails {
            let Some(email) = emails.get(link.email.as_str()) else {
                continue;
            };
            if !seen.insert(email.id.as_str()) || email.evidence != Some(Evidence::Name) {
                continue;
            }
            let Some(envelope) = envelopes.get(email.id.as_str()) else {
                continue;
            };
            scanned += 1;
            let text = whole_text(envelope);
            if !surfaces
                .iter()
                .any(|surface| term_present(&text, surface, true))
            {
                offenders.push(format!(
                    "{} misses the '{}' surface",
                    email.id,
                    surfaces.join("' / '")
                ));
            }
        }
    }
    Verdict {
        name: "strict-evidence-surfaces",
        pass: offenders.is_empty(),
        detail: format!(
            "{}/{} name-evidenced members carry the matter surface{} {}",
            scanned - offenders.len(),
            scanned,
            if offenders.is_empty() {
                String::new()
            } else {
                format!(": {}", offenders.join("; "))
            },
            "(spec-112 §7 evidence gate)"
        ),
    }
}

/// Top-k emails the diversity-repair round should rewrite: score is the
/// max same-sender 3-gram Jaccard (the echo the round's prompt targets)
/// plus a full point each for a body outside its ±25% length band,
/// membership in a shared-subject echo group, a persona-bleed finding,
/// or a same-sender near-duplicate at or past the nn cap. Ties break by
/// email id so the list is deterministic.
pub fn worst_offenders(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
    k: usize,
) -> Vec<String> {
    let echo_groups = subject_echo_offenders(world, jobs, envelopes);
    let echo_members: HashSet<&str> = echo_groups
        .iter()
        .flat_map(|(_, ids)| ids.iter().map(String::as_str))
        .collect();
    let bleed_members: HashSet<String> = persona_bleed_hits(world, jobs, envelopes)
        .into_iter()
        .map(|(email_id, _)| email_id)
        .collect();
    let mut scored: Vec<(f64, String)> = Vec::new();
    for job in accepted(jobs, envelopes) {
        let similarity = max_same_sender_jaccard(jobs, envelopes, job);
        let length_miss = if in_length_band(job, &envelopes[&job.spec.email_id]) {
            0.0
        } else {
            1.0
        };
        let echo_miss = if echo_members.contains(job.spec.email_id.as_str()) {
            1.0
        } else {
            0.0
        };
        let bleed_miss = if bleed_members.contains(&job.spec.email_id) {
            1.0
        } else {
            0.0
        };
        let twin_miss = if similarity >= NN_JACCARD_CAP {
            1.0
        } else {
            0.0
        };
        let score = similarity + length_miss + echo_miss + bleed_miss + twin_miss;
        if score > 0.0 {
            scored.push((score, job.spec.email_id.clone()));
        }
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.into_iter().take(k).map(|(_, id)| id).collect()
}

/// The two same-sender bodies most similar to this email, for the
/// diversity-repair prompt to quote. Empty when no same-sender
/// neighbor crosses zero similarity.
pub fn nearest_same_sender(
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
    email_id: &str,
) -> Vec<String> {
    let Some(job) = jobs.iter().find(|job| job.spec.email_id == email_id) else {
        return Vec::new();
    };
    let own = ngram_set(&tokenize(&envelopes[email_id].body), NN_NGRAM_SIZE);
    let mut ranked: Vec<(f64, String)> = jobs
        .iter()
        .filter(|other| {
            other.spec.email_id != email_id
                && sender_key(other) == sender_key(job)
                && envelopes.contains_key(&other.spec.email_id)
        })
        .map(|other| {
            let grams = ngram_set(
                &tokenize(&envelopes[&other.spec.email_id].body),
                NN_NGRAM_SIZE,
            );
            (jaccard(&own, &grams), other.spec.email_id.clone())
        })
        .filter(|(similarity, _)| *similarity > 0.0)
        .collect();
    ranked.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    ranked.into_iter().take(2).map(|(_, id)| id).collect()
}

fn trap_leaks(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<String> {
    let mut leaks = Vec::new();
    for person in world.cast.people.iter().filter(|person| person.trap) {
        for job in jobs {
            if designated(job, &person.id) {
                continue;
            }
            let Some(envelope) = envelopes.get(&job.spec.email_id) else {
                continue;
            };
            let text = whole_text(envelope);
            for surface in compile::entity_surfaces(world, &person.id, true) {
                if term_present(&text, &surface, true) {
                    leaks.push(format!(
                        "{} leaks trap surface '{}' of {}",
                        job.spec.email_id, surface, person.id
                    ));
                }
            }
        }
    }
    leaks
}

fn designated(job: &EmailJob, entity_id: &str) -> bool {
    job.email
        .mentions
        .iter()
        .any(|mention| mention == entity_id)
        || job
            .spec
            .aliases
            .iter()
            .any(|directive| directive.entity_id == entity_id)
}

fn persona_bleeds(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<String> {
    let sender_of: std::collections::HashMap<&str, &str> = jobs
        .iter()
        .filter_map(|job| {
            job.email
                .sender
                .person
                .as_deref()
                .map(|person| (job.spec.email_id.as_str(), person))
        })
        .collect();
    persona_bleed_hits(world, jobs, envelopes)
        .into_iter()
        .map(|(email_id, persona_id)| {
            format!(
                "{email_id} (sender {}) echoes {persona_id}'s writing samples",
                sender_of.get(email_id.as_str()).copied().unwrap_or("?")
            )
        })
        .collect()
}

/// Every accepted email whose body echoes a persona's writing samples,
/// paired with the persona — the id-level view the diversity-repair
/// round targets.
fn persona_bleed_hits(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<(String, String)> {
    let mut bleeds = Vec::new();
    for persona in &world.personas {
        let sample_grams = sample_grams(persona);
        if sample_grams.is_empty() {
            continue;
        }
        let owner = world
            .cast
            .people
            .iter()
            .find(|person| person.persona.as_deref() == Some(persona.id.as_str()))
            .map(|person| person.id.clone());
        for job in jobs {
            let Some(sender_id) = job.email.sender.person.as_deref() else {
                continue;
            };
            if owner.as_deref() == Some(sender_id) {
                continue;
            }
            let Some(envelope) = envelopes.get(&job.spec.email_id) else {
                continue;
            };
            let body_grams = ngram_set(&tokenize(&envelope.body), BLEED_NGRAM_SIZE);
            let mut shared: Vec<String> = body_grams.intersection(&sample_grams).cloned().collect();
            shared.sort_unstable();
            let clusters = overlapping_phrases(&shared, BLEED_NGRAM_SIZE);
            let lifted = clusters
                .iter()
                .any(|cluster| cluster.split(' ').count() >= BLEED_LIFTED_TOKENS);
            if clusters.len() >= BLEED_MIN_SHARED_GRAMS || lifted {
                bleeds.push((job.spec.email_id.clone(), persona.id.clone()));
            }
        }
    }
    bleeds
}

fn sample_grams(persona: &Persona) -> HashSet<String> {
    persona
        .writing_samples
        .iter()
        .flat_map(|sample| ngram_set(&tokenize(sample), BLEED_NGRAM_SIZE).into_iter())
        .collect()
}

/// Sliding n-gram windows over one underlying phrase overlap each other;
/// a single common expression ("I want to make sure") yields several
/// shared windows but is one borrowed phrase, not several.
fn overlapping_phrases(grams: &[String], n: usize) -> Vec<String> {
    let tokens: Vec<Vec<&str>> = grams.iter().map(|g| g.split(' ').collect()).collect();
    let mut clusters: Vec<Vec<&str>> = Vec::new();
    for gram in &tokens {
        let matching = clusters.iter().position(|cluster| {
            cluster.windows(n).any(|window| overlaps(window, gram))
                || gram.windows(n).any(|window| overlaps(cluster, window))
        });
        match matching {
            Some(index) => {
                let additions: Vec<&str> = gram
                    .iter()
                    .copied()
                    .filter(|t| !clusters[index].contains(t))
                    .collect();
                clusters[index].extend(additions);
            }
            None => clusters.push(gram.clone()),
        }
    }
    clusters.into_iter().map(|c| c.join(" ")).collect()
}

fn overlaps(a: &[&str], b: &[&str]) -> bool {
    let max_k = a.len().min(b.len()).saturating_sub(1);
    (1..=max_k).any(|k| a.ends_with(&b[..k]) || b.ends_with(&a[..k]))
}

fn length_fidelity(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let accepted = accepted(jobs, envelopes);
    if accepted.is_empty() {
        return Verdict {
            name: "length-fidelity",
            pass: true,
            detail: "no accepted bodies".to_string(),
        };
    }
    let within = accepted
        .iter()
        .filter(|job| in_length_band(job, &envelopes[&job.spec.email_id]))
        .count();
    let share = within as f64 / accepted.len() as f64;
    Verdict {
        name: "length-fidelity",
        pass: share >= LENGTH_FLOOR_SHARE,
        detail: format!(
            "{within}/{} bodies within the ±{:.0}% band ({share:.3} vs floor {LENGTH_FLOOR_SHARE})",
            accepted.len(),
            STYLE_TOLERANCE * 100.0
        ),
    }
}

fn in_length_band(job: &EmailJob, envelope: &BodyEnvelope) -> bool {
    let (min, max) = job.email.style_slot.length_words;
    let words = envelope.body.split_whitespace().count() as f64;
    words >= min as f64 * (1.0 - STYLE_TOLERANCE) && words <= max as f64 * (1.0 + STYLE_TOLERANCE)
}

fn distinct2(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let mut ratios = Vec::new();
    for group in sender_groups(jobs, envelopes).values() {
        if group.len() < 3 {
            continue;
        }
        let tokens: Vec<String> = group
            .iter()
            .flat_map(|envelope| tokenize(&envelope.1.body))
            .collect();
        if tokens.len() < 2 {
            continue;
        }
        let total = tokens.len() - 1;
        let distinct = tokens.windows(2).collect::<HashSet<_>>().len();
        ratios.push(distinct as f64 / total as f64);
    }
    if ratios.is_empty() {
        return Verdict {
            name: "distinct-2",
            pass: true,
            detail: "no sender authored 3+ accepted emails".to_string(),
        };
    }
    let mean = ratios.iter().sum::<f64>() / ratios.len() as f64;
    Verdict {
        name: "distinct-2",
        pass: mean >= DISTINCT2_FLOOR,
        detail: format!(
            "mean same-sender bigram type/token ratio {mean:.3} vs floor {DISTINCT2_FLOOR} over {} senders",
            ratios.len()
        ),
    }
}

fn nn_similarity(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let mut worst: Option<(f64, String, String)> = None;
    for group in sender_groups(jobs, envelopes).values() {
        if group.len() < 2 {
            continue;
        }
        let grams: Vec<(String, HashSet<String>)> = group
            .iter()
            .map(|envelope| {
                (
                    envelope.0.to_string(),
                    ngram_set(&tokenize(&envelope.1.body), NN_NGRAM_SIZE),
                )
            })
            .collect();
        for (index, (id_a, grams_a)) in grams.iter().enumerate() {
            for (id_b, grams_b) in grams.iter().skip(index + 1) {
                let similarity = jaccard(grams_a, grams_b);
                if worst.as_ref().is_none_or(|(best, _, _)| similarity > *best) {
                    worst = Some((similarity, id_a.clone(), id_b.clone()));
                }
            }
        }
    }
    match worst {
        None => Verdict {
            name: "nn-similarity",
            pass: true,
            detail: "no same-sender pair to compare".to_string(),
        },
        Some((similarity, id_a, id_b)) if similarity >= NN_JACCARD_CAP => Verdict {
            name: "nn-similarity",
            pass: false,
            detail: format!("{id_a} and {id_b} at {similarity:.3} ≥ {NN_JACCARD_CAP}"),
        },
        Some((similarity, _, _)) => Verdict {
            name: "nn-similarity",
            pass: true,
            detail: format!("max same-sender 3-gram Jaccard {similarity:.3} < {NN_JACCARD_CAP}"),
        },
    }
}

/// Greeting variety measured on the OUTPUT: the opener of each
/// accepted personal body, not the greeting family the world
/// assigned. Five distinct openers with none stamping more than 60%
/// of the corpus; cold-shape jobs carry no greeting by design and
/// never count.
fn greeting_variety(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let openers: Vec<String> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| job.email.class == EmailClass::Personal)
        .filter(|job| !job.spec.cold_shape)
        .map(|job| body_opener(&envelopes[&job.spec.email_id].body))
        .collect();
    if openers.is_empty() {
        return Verdict {
            name: "greeting-variety",
            pass: true,
            detail: "no personal emails".to_string(),
        };
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for opener in &openers {
        *counts.entry(opener.as_str()).or_default() += 1;
    }
    let counted = counts
        .iter()
        .map(|(opener, count)| format!("{opener} {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    let (top, top_count) = counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))
        .expect("openers non-empty");
    let share = *top_count as f64 / openers.len() as f64;
    let distinct = counts.len();
    Verdict {
        name: "greeting-variety",
        pass: share <= GREETING_MAX_SHARE && distinct >= GREETING_MIN_DISTINCT,
        detail: format!(
            "{distinct} distinct greeting openers ({counted}), top '{top}' {top_count}/{} ({share:.3} vs cap {GREETING_MAX_SHARE}), needs ≥{GREETING_MIN_DISTINCT} distinct",
            openers.len()
        ),
    }
}

/// The opener of a body: its first non-empty line's leading greeting
/// word, lowercased. "Good morning" reads as its own opener; a line
/// that starts with anything else buckets by that word, and a body
/// with no usable first line has no greeting at all.
fn body_opener(body: &str) -> String {
    let Some(first) = body.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return "none".to_string();
    };
    let lowered = first.to_lowercase();
    if starts_with_word(&lowered, "good morning") {
        return "good morning".to_string();
    }
    let opener: String = lowered
        .chars()
        .take_while(|c| c.is_alphanumeric())
        .collect();
    if opener.is_empty() {
        "none".to_string()
    } else {
        opener
    }
}

pub(crate) fn starts_with_word(line: &str, word: &str) -> bool {
    match line.strip_prefix(word) {
        Some(rest) => rest.chars().next().is_none_or(|c| !c.is_alphanumeric()),
        None => false,
    }
}

/// Accepted emails grouped by normalized subject where the group is an
/// echo and the subject is not a world pin — pinned subjects are
/// deliberate (subject-collision pairs, fixed-thread subjects) and
/// never count against the corpus. A thread's own members share its
/// subject line by the thread law (replies carry the opener's
/// subject), so echo counts distinct threads, not emails: one thread
/// repeating its subject never trips the cap no matter how long the
/// conversation runs.
fn subject_echo_offenders(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<(String, Vec<String>)> {
    let pinned: HashSet<String> = world
        .threads
        .iter()
        .filter_map(|thread| thread.subject_pinned.as_deref())
        .map(normalize_subject)
        .collect();
    let mut groups: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for job in accepted(jobs, envelopes) {
        let subject = normalize_subject(&envelopes[&job.spec.email_id].subject);
        if subject.is_empty() {
            continue;
        }
        groups
            .entry(subject)
            .or_default()
            .push((job.spec.thread_id.clone(), job.spec.email_id.clone()));
    }
    groups
        .into_iter()
        .filter(|(subject, members)| {
            let threads: HashSet<&str> =
                members.iter().map(|(thread, _)| thread.as_str()).collect();
            threads.len() > SUBJECT_ECHO_MAX && !pinned.contains(subject)
        })
        .map(|(subject, members)| {
            (
                subject,
                members.into_iter().map(|(_, email_id)| email_id).collect(),
            )
        })
        .collect()
}

fn subject_echo(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Verdict {
    let offenders = subject_echo_offenders(world, jobs, envelopes);
    if offenders.is_empty() {
        return Verdict {
            name: "subject-echo",
            pass: true,
            detail: format!("no normalized subject spanning more than {SUBJECT_ECHO_MAX} threads"),
        };
    }
    let detail = offenders
        .iter()
        .map(|(subject, ids)| format!("'{subject}' on {}", ids.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    Verdict {
        name: "subject-echo",
        pass: false,
        detail: format!("subjects spanning more than {SUBJECT_ECHO_MAX} threads: {detail}"),
    }
}

/// Strip repeated reply/forward prefixes, trim, and fold case: two
/// subjects echo when they share this form.
pub(crate) fn normalize_subject(subject: &str) -> String {
    let mut rest = subject.trim();
    while let Some(tail) = strip_reply_prefix(rest) {
        rest = tail;
    }
    rest.trim().to_lowercase()
}

fn accepted<'a>(
    jobs: &'a [EmailJob],
    envelopes: &'a BTreeMap<String, BodyEnvelope>,
) -> Vec<&'a EmailJob> {
    jobs.iter()
        .filter(|job| envelopes.contains_key(&job.spec.email_id))
        .collect()
}

fn sender_groups<'a>(
    jobs: &'a [EmailJob],
    envelopes: &'a BTreeMap<String, BodyEnvelope>,
) -> BTreeMap<String, Vec<(&'a str, &'a BodyEnvelope)>> {
    let mut groups: BTreeMap<String, Vec<(&'a str, &'a BodyEnvelope)>> = BTreeMap::new();
    for job in accepted(jobs, envelopes) {
        groups
            .entry(sender_key(job))
            .or_default()
            .push((job.spec.email_id.as_str(), &envelopes[&job.spec.email_id]));
    }
    groups
}

pub(crate) fn sender_key(job: &EmailJob) -> String {
    job.email
        .sender
        .person
        .clone()
        .or_else(|| job.email.sender.organization.clone())
        .unwrap_or_else(|| job.email.sender.address.clone())
}

fn max_same_sender_jaccard(
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
    job: &EmailJob,
) -> f64 {
    jobs.iter()
        .filter(|other| {
            other.spec.email_id != job.spec.email_id && sender_key(other) == sender_key(job)
        })
        .filter_map(|other| envelopes.get(&other.spec.email_id))
        .map(|envelope| {
            jaccard(
                &ngram_set(
                    &tokenize(&envelopes[&job.spec.email_id].body),
                    NN_NGRAM_SIZE,
                ),
                &ngram_set(&tokenize(&envelope.body), NN_NGRAM_SIZE),
            )
        })
        .fold(0.0, f64::max)
}

fn whole_text(envelope: &BodyEnvelope) -> String {
    match &envelope.signature {
        Some(signature) => format!("{}\n{}\n{}", envelope.subject, envelope.body, signature),
        None => format!("{}\n{}", envelope.subject, envelope.body),
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

fn ngram_set(tokens: &[String], n: usize) -> HashSet<String> {
    if tokens.len() < n {
        return HashSet::new();
    }
    tokens.windows(n).map(|gram| gram.join(" ")).collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    a.intersection(b).count() as f64 / a.union(b).count() as f64
}

#[cfg(test)]
mod tests {
    use super::overlapping_phrases;

    fn bridged() -> Vec<String> {
        vec![
            "alpha beta gamma delta epsilon".to_string(),
            "beta gamma delta epsilon zeta".to_string(),
            "delta epsilon zeta eta theta".to_string(),
        ]
    }

    #[test]
    fn phrase_clustering_is_order_insensitive() {
        let grams = bridged();
        let baseline = overlapping_phrases(&grams, 5).len();
        let mut rotated = grams.clone();
        rotated.rotate_left(1);
        let reversed: Vec<String> = grams.iter().rev().cloned().collect();
        assert_eq!(
            overlapping_phrases(&rotated, 5).len(),
            baseline,
            "HashSet intersection order must not change the verdict"
        );
        assert_eq!(overlapping_phrases(&reversed, 5).len(), baseline);
        assert_eq!(baseline, 1, "a bridged run of windows is one phrase");
    }

    #[test]
    fn disjoint_grams_stay_separate_phrases() {
        let grams = vec![
            "i want to make sure".to_string(),
            "the kiln schedule slipped again".to_string(),
        ];
        assert_eq!(overlapping_phrases(&grams, 5).len(), 2);
    }
}
