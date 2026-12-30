//! Report-card dimension scorers. Classification joins truth emails to
//! predictions by message id, threading compares cluster labels over
//! multi-email truth threads, matters compare membership sets from both
//! the email's and the matter's seat, extraction and resolution grade
//! entity mentions and alias groupings, ask buckets answers by
//! gradeability, and trust distills the failure signals those lines
//! surface. Pure functions over the scoring IR; nothing here touches
//! I/O.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::metrics::{
    adjusted_mutual_information, adjusted_rand_index, b_cubed, lists_equal_as_sets, set_prf1,
};
use super::model;

/// One repeat's report card: one line per scored dimension.
#[derive(Debug, Clone, Default)]
pub struct Card {
    pub classification: ClassificationLine,
    pub threading: ThreadingLine,
    pub matters: MattersLine,
    pub extraction: ExtractionLine,
    pub resolution: ResolutionLine,
    pub ask: AskLine,
    pub trust: TrustLine,
    pub facts: FactsLine,
}

/// Email classification: micro accuracy plus per-class F1 over the
/// truth-side classes. A truth email with no prediction, or a None
/// predicted class, counts as wrong; a predicted class landing on the
/// wrong truth email cuts that class's precision.
#[derive(Debug, Clone, Default)]
pub struct ClassificationLine {
    pub dash: bool,
    pub per_class_f1: Vec<(String, f64)>,
    pub accuracy: f64,
    /// Always None: flags ride in the IR but no dimension grades them.
    pub flag_accuracy: Option<f64>,
    pub n: usize,
}

/// Conversation threading over truth threads holding two or more
/// emails, scored by AMI and ARI between truth threads and predicted
/// conversations.
#[derive(Debug, Clone, Default)]
pub struct ThreadingLine {
    pub ami: f64,
    pub ari: f64,
    pub cluster_count: usize,
    pub mean_cluster_size: f64,
    pub singleton_merges: usize,
    pub n_emails: usize,
}

/// Matter reconstruction from two seats: the email view scores, per
/// truth email, whether the right emails sit together (B³-style
/// co-membership — an email's peers are the union of every matter
/// containing it, itself included, and labels never cross the
/// gold/predicted namespaces), the matter view pairs every truth
/// matter with its best-overlap prediction.
#[derive(Debug, Clone, Default)]
pub struct MattersLine {
    pub dash: bool,
    pub email_view: (f64, f64, f64),
    pub matter_view: (f64, f64, f64),
    pub n_matters: usize,
    /// Gold one-email matters whose email landed in a predicted
    /// gathering larger than itself — the nature-never-merges rule,
    /// named. `n_singletons` is the at-risk population; a
    /// dual-linked singleton (its email also belongs to another gold
    /// matter) is unmeasurable and excluded from both.
    pub singleton_merges: usize,
    pub n_singletons: usize,
    /// Predicted matters holding emails from two gold matters no
    /// single gold email legitimately bridges — the
    /// assertable-relation rule, named. `n_fusable` counts predicted
    /// matters holding ≥2 distinct gold-member emails (a
    /// dual-linked email spanning both matters alone is correct
    /// filing, never a fusion).
    pub cross_fusions: usize,
    pub n_fusable: usize,
}

/// Gold rows on one in-text surface and how many were caught. A gold
/// row counts caught when its (email, entity) pair was predicted —
/// whatever surface the prediction itself reported.
#[derive(Debug, Clone, Default)]
pub struct SurfaceRecall {
    pub gold: usize,
    pub caught: usize,
}

/// Entity-mention extraction over message-bound mentions (aggregate
/// mentions — message None — are contact-book facts and stay unscored):
/// set F1 on (email, entity) pairs over the in-text surfaces only
/// (prose, greeting, sign_off; header rows are tagged but never
/// scored) — the prediction set holds every pair each alias-resolved
/// mention resolves to — scored against each truth entity's gold
/// in-text emails, matched surface-agnostically at the pair level.
/// Correct and missed count gold pairs covered and uncovered; spurious
/// counts mentions with no gold-mentioned resolution (or no resolution
/// at all), trap_spurious the spurious ones resolving even partly to a
/// trap entity. The per-surface fields are the recall breakdown of
/// gold by surface plus diagnostic tallies of what the app reported.
#[derive(Debug, Clone, Default)]
pub struct ExtractionLine {
    pub f1: f64,
    pub correct: usize,
    pub missed: usize,
    /// Mention-level: predictions whose name hit no alias form at all,
    /// or resolved to no gold-mentioned entity. A shared-form mention
    /// with one gold sibling stays out of this counter — its twin pair
    /// shows up in `n_predicted` instead.
    pub spurious: usize,
    pub trap_spurious: usize,
    pub n_gold: usize,
    /// Pair-level denominator: distinct (email, entity) pairs the
    /// predictions seeded, fan-out included. `correct/n_predicted` is
    /// the honest precision the F1 actually uses.
    pub n_predicted: usize,
    pub prose: SurfaceRecall,
    pub greeting: SurfaceRecall,
    pub sign_off: SurfaceRecall,
    pub header_unscored: usize,
    pub predicted_prose: usize,
    pub predicted_greeting: usize,
    pub predicted_sign_off: usize,
}

/// Alias-to-canonical resolution scored over alias occurrences (truth
/// entity × alias × gold-mentioned email): canonical accuracy, B³ over
/// the occurrence clustering (computed again without single-alias
/// entities), and merge counts. Dash until the pipeline emits
/// resolutions.
#[derive(Debug, Clone, Default)]
pub struct ResolutionLine {
    pub dash: bool,
    pub canonical_accuracy: f64,
    pub b3: f64,
    pub b3_no_singletons: f64,
    pub false_merges: usize,
    pub missed_merges: usize,
    pub n: usize,
}

/// Ask answers split into two grading tiers. The strict tier carries
/// the headline: refusals, counts, name/org projections (sole or
/// joint), typed values, and entity lists — all graded through the
/// typed form, all-or-nothing. The recorded tier — every other
/// answered query (email yields, record-valued lists, free prose) —
/// appears in the report with expected vs actual but contributes no
/// score. Never-answered asks take the no-path bucket whatever their
/// tier.
#[derive(Debug, Clone, Default)]
pub struct AskLine {
    pub strict_total: usize,
    pub strict_correct: usize,
    pub recorded: usize,
    pub no_path: usize,
    pub no_match_literal: usize,
    /// The recorded tier's expected-vs-actual entries, in truth-query
    /// order — the report card's recorded section. Purely informational.
    pub recorded_items: Vec<RecordedAsk>,
    /// One diagnostic per graded list question whose answer set was
    /// not exact — what was missed and what was invented. Diagnostic
    /// ONLY: the verdict is all-or-nothing, these lines never credit.
    pub list_diagnostics: Vec<ListDiagnostic>,
    /// One diagnostic per graded value question whose answer was not
    /// exact — gold kind+payload beside the observed one. Diagnostic
    /// ONLY, same never-credit rule as the list lines.
    pub value_diagnostics: Vec<ValueDiagnostic>,
}

/// One graded list question's set-difference diagnostics: how many
/// names the rows carried, and which expected names were missed /
/// which invented names appeared. Sorted; never graded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDiagnostic {
    pub query_id: String,
    pub got: usize,
    pub expected: usize,
    pub missed: Vec<String>,
    pub invented: Vec<String>,
}

/// One graded value question's mismatch diagnostics: the gold kind and
/// payload beside the form's observed kind and payload (None when the
/// form answered with no typed value). Diagnostic only — never graded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueDiagnostic {
    pub query_id: String,
    pub expected: String,
    pub observed: Option<String>,
}

/// One recorded-tier query's side-by-side line: the manifest's expected
/// answer rendered compactly, and the repeat's actual answer text (None
/// when the ask never produced one). Diagnostics only — never graded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAsk {
    pub query_id: String,
    pub expected: String,
    pub actual: Option<String>,
}

/// Trust signals distilled from the other lines rather than scored
/// directly: invented trap mentions, refusals the pipeline should have
/// made but answered instead, and cross-entity false merges.
#[derive(Debug, Clone, Default)]
pub struct TrustLine {
    pub trap_inventions: usize,
    pub missed_refusals: usize,
    pub false_merges: usize,
}

/// Fact agreement for one kind, per gold row: recall counts rows with
/// a stored fact of the mapped kind (any supersession status) on the
/// email; exact-value counts day-equal dates / numeric-equal numbers /
/// exact text; the evidence audit counts stored evidence that is a
/// whitespace-normalized substring of that email's body. The failure
/// buckets are mutually exclusive and sum with the passes to gold:
/// absent → recall_miss; typed facts present but none comparable of
/// the mapped kind → structure; right kind, wrong value → value_miss;
/// value right, evidence bad → evidence_miss.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactKindLine {
    pub gold: usize,
    pub recall_hits: usize,
    pub exact_value: usize,
    pub evidence_ok: usize,
    pub recall_miss: usize,
    pub structure: usize,
    pub value_miss: usize,
    pub evidence_miss: usize,
}

/// Typed-fact agreement across the four graded kinds. Dashed when the
/// manifest carries no fact gold (a pre-v5 manifest, or a world with
/// none) — every other dimension keeps scoring unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactsLine {
    pub dash: bool,
    pub deadline: FactKindLine,
    pub amount: FactKindLine,
    pub promise: FactKindLine,
    pub status: FactKindLine,
    /// Stored graded-kind facts that match no gold row of their kind
    /// and pass the body audit — diagnostic count only, never a gate.
    pub extraneous: usize,
    /// Set when grading itself could not run as specified: a gold row
    /// whose email carries no corpus body would let the evidence audit
    /// pass vacuously, so the row counts unproven and the card carries
    /// the error. A set error can never score perfect.
    pub grading_error: Option<String>,
}

/// Scores one repeat's predictions against the manifest's answer key.
pub fn score(predictions: &model::Predictions, truth: &model::Truth) -> Card {
    let extraction = score_extraction(predictions, truth);
    let resolution = score_resolution(predictions, truth);
    let (ask, missed_refusals) = score_ask(predictions, truth);
    let trust = score_trust(&extraction, &resolution, missed_refusals);
    Card {
        classification: score_classification(predictions, truth),
        threading: score_threading(predictions, truth),
        matters: score_matters(predictions, truth),
        extraction,
        resolution,
        ask,
        trust,
        facts: score_facts(predictions, truth),
    }
}

// --- shared numerics --------------------------------------------------------

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

fn harmonic_f1(precision: f64, recall: f64) -> f64 {
    if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    }
}

// --- classification ---------------------------------------------------------

fn score_classification(
    predictions: &model::Predictions,
    truth: &model::Truth,
) -> ClassificationLine {
    let dash = predictions.messages.iter().all(|m| m.class.is_none());
    if dash {
        return ClassificationLine {
            dash: true,
            ..ClassificationLine::default()
        };
    }

    let by_rfc_id: HashMap<&str, &model::PredictedMessage> = predictions
        .messages
        .iter()
        .map(|m| (m.rfc_message_id.as_str(), m))
        .collect();

    let mut classes: BTreeSet<&str> = BTreeSet::new();
    let mut tallies: HashMap<&str, [usize; 3]> = HashMap::new();
    let mut correct = 0usize;
    for email in &truth.emails {
        let gold = email.class.as_str();
        classes.insert(gold);
        let predicted = by_rfc_id
            .get(email.rfc_message_id.as_str())
            .and_then(|m| m.class.as_deref());
        if predicted == Some(gold) {
            correct += 1;
            tallies.entry(gold).or_default()[0] += 1;
        } else {
            tallies.entry(gold).or_default()[2] += 1;
            if let Some(wrong_class) = predicted {
                tallies.entry(wrong_class).or_default()[1] += 1;
            }
        }
    }

    let per_class_f1 = classes
        .iter()
        .map(|class| {
            let [hits, false_hits, misses] = tallies[class];
            (class.to_string(), f1_from_tallies(hits, false_hits, misses))
        })
        .collect();

    let joined_flags: Vec<(&model::Flags, &model::Flags)> = truth
        .emails
        .iter()
        .filter_map(|email| {
            by_rfc_id
                .get(email.rfc_message_id.as_str())
                .and_then(|m| m.flags.as_ref())
                .map(|predicted| (&email.flags, predicted))
        })
        .collect();
    let flag_accuracy = (!joined_flags.is_empty()).then(|| {
        ratio(
            joined_flags
                .iter()
                .filter(|(gold, predicted)| {
                    gold.is_mailing_list == predicted.is_mailing_list
                        && gold.is_otp == predicted.is_otp
                        && gold.spam == predicted.spam
                })
                .count(),
            joined_flags.len(),
        )
    });

    ClassificationLine {
        dash: false,
        per_class_f1,
        accuracy: ratio(correct, truth.emails.len()),
        flag_accuracy,
        n: truth.emails.len(),
    }
}

fn f1_from_tallies(hits: usize, false_hits: usize, misses: usize) -> f64 {
    harmonic_f1(ratio(hits, hits + false_hits), ratio(hits, hits + misses))
}

// --- threading ----------------------------------------------------------------

fn score_threading(predictions: &model::Predictions, truth: &model::Truth) -> ThreadingLine {
    let thread_len: HashMap<&str, usize> = truth
        .threads
        .iter()
        .map(|t| (t.id.as_str(), t.emails.len()))
        .collect();

    let by_rfc_id: HashMap<&str, &model::PredictedMessage> = predictions
        .messages
        .iter()
        .map(|m| (m.rfc_message_id.as_str(), m))
        .collect();

    let mut truth_labels: Vec<String> = Vec::new();
    let mut predicted_labels: Vec<String> = Vec::new();
    for email in &truth.emails {
        if !matches!(thread_len.get(email.thread_id.as_str()), Some(len) if *len >= 2) {
            continue;
        }
        truth_labels.push(email.thread_id.clone());
        let predicted = match by_rfc_id.get(email.rfc_message_id.as_str()) {
            Some(m) => m.conversation_id.to_string(),
            None => format!("missing:{}", email.id),
        };
        predicted_labels.push(predicted);
    }

    let n_emails = truth_labels.len();
    let cluster_count = predicted_labels.iter().collect::<HashSet<_>>().len();

    let mut conversation_len: HashMap<i64, usize> = HashMap::new();
    for m in &predictions.messages {
        *conversation_len.entry(m.conversation_id).or_insert(0) += 1;
    }
    let singleton_merges = truth
        .emails
        .iter()
        .filter(|email| thread_len.get(email.thread_id.as_str()).copied() == Some(1))
        .filter(|email| {
            by_rfc_id
                .get(email.rfc_message_id.as_str())
                .and_then(|m| conversation_len.get(&m.conversation_id))
                .is_some_and(|len| *len >= 2)
        })
        .count();

    ThreadingLine {
        ami: adjusted_mutual_information(&truth_labels, &predicted_labels),
        ari: adjusted_rand_index(&truth_labels, &predicted_labels),
        cluster_count,
        mean_cluster_size: ratio(n_emails, cluster_count),
        singleton_merges,
        n_emails,
    }
}

// --- matters -------------------------------------------------------------------

// Truth matters reference email ids; predicted matters reference bare
// RFC Message-IDs (the only message key the pipeline emits). Every
// comparison translates truth ids to rfc ids first.
fn score_matters(predictions: &model::Predictions, truth: &model::Truth) -> MattersLine {
    let Some(predicted_matters) = predictions.matters.as_deref() else {
        return MattersLine {
            dash: true,
            ..MattersLine::default()
        };
    };

    let rfc_of: HashMap<&str, &str> = truth
        .emails
        .iter()
        .map(|e| (e.id.as_str(), e.rfc_message_id.as_str()))
        .collect();

    // Email view, B³-style: for each truth email, the gold peer set is
    // the union (over every gold matter containing it) of that
    // matter's emails, itself included; the predicted peer set is the
    // same over predicted matters containing its RFC id. An email in
    // no matter on a side is its own singleton peer. Comparing peer
    // sets — not matter labels — makes the score immune to the two
    // namespaces never agreeing (a perfect grouping under foreign ids
    // scores 1.0, and noise filing lands on precision, not on a
    // namespace miss).
    let mut gold_peers: HashMap<&str, HashSet<&str>> = HashMap::new();
    for matter in &truth.matters {
        let members: Vec<&str> = matter
            .emails
            .iter()
            .filter_map(|id| rfc_of.get(id.as_str()).copied())
            .collect();
        for rfc in &members {
            gold_peers
                .entry(*rfc)
                .or_default()
                .extend(members.iter().copied());
        }
    }
    let mut predicted_peers: HashMap<&str, HashSet<&str>> = HashMap::new();
    for matter in predicted_matters {
        let members: Vec<&str> = matter.emails.iter().map(String::as_str).collect();
        for rfc in &members {
            predicted_peers
                .entry(*rfc)
                .or_default()
                .extend(members.iter().copied());
        }
    }

    let mut email_sums = (0.0, 0.0, 0.0);
    for email in &truth.emails {
        let rfc = email.rfc_message_id.as_str();
        let mut gold: HashSet<&str> = HashSet::from([rfc]);
        if let Some(peers) = gold_peers.get(rfc) {
            gold.extend(peers.iter().copied());
        }
        let mut predicted: HashSet<&str> = HashSet::from([rfc]);
        if let Some(peers) = predicted_peers.get(rfc) {
            predicted.extend(peers.iter().copied());
        }
        let (p, r, f) = set_prf1(&gold, &predicted);
        email_sums.0 += p;
        email_sums.1 += r;
        email_sums.2 += f;
    }
    let n_emails = truth.emails.len();
    let email_view = if n_emails == 0 {
        (0.0, 0.0, 0.0)
    } else {
        (
            email_sums.0 / n_emails as f64,
            email_sums.1 / n_emails as f64,
            email_sums.2 / n_emails as f64,
        )
    };

    let mut precision_sum = 0.0;
    let mut recall_sum = 0.0;
    for gold_matter in &truth.matters {
        let gold_rfc: HashSet<&str> = gold_matter
            .emails
            .iter()
            .filter_map(|id| rfc_of.get(id.as_str()).copied())
            .collect();
        let mut partner: Option<(&model::PredictedMatter, usize)> = None;
        for candidate in predicted_matters {
            let overlap = candidate
                .emails
                .iter()
                .filter(|e| gold_rfc.contains(e.as_str()))
                .count();
            if overlap == 0 {
                continue;
            }
            let takes_it = match partner {
                None => true,
                Some((best, best_overlap)) => {
                    overlap > best_overlap || (overlap == best_overlap && candidate.key < best.key)
                }
            };
            if takes_it {
                partner = Some((candidate, overlap));
            }
        }
        let Some((matched, overlap)) = partner else {
            continue;
        };
        precision_sum += ratio(overlap, matched.emails.len());
        recall_sum += ratio(overlap, gold_matter.emails.len());
    }

    let n_matters = truth.matters.len();
    let matter_view = if n_matters == 0 {
        (0.0, 0.0, 0.0)
    } else {
        let p = precision_sum / n_matters as f64;
        let r = recall_sum / n_matters as f64;
        (p, r, harmonic_f1(p, r))
    };

    // Named rulebook counters. A gold singleton is "wrongly merged"
    // when its email's predicted peer set grew beyond itself (the
    // email sits in a gathering with strangers or other works). A
    // gold singleton whose email is dual-linked into another matter
    // is unmeasurable — its gold peers already exceed itself, and
    // per-conversation prediction can never keep it alone — so it
    // counts in neither numerator nor denominator. A predicted matter
    // "fuses" when it holds emails from two gold matters whose member
    // sets inside it are disjoint — a dual-linked email belonging to
    // both gold matters intersects the sets and is correct filing,
    // not a fusion.
    let mut singleton_merges = 0usize;
    let mut n_singletons = 0usize;
    for gold_matter in &truth.matters {
        if gold_matter.emails.len() != 1 {
            continue;
        }
        let Some(rfc) = gold_matter
            .emails
            .iter()
            .next()
            .and_then(|id| rfc_of.get(id.as_str()))
        else {
            continue;
        };
        if gold_peers.get(*rfc).is_some_and(|peers| peers.len() > 1) {
            continue;
        }
        n_singletons += 1;
        if predicted_peers
            .get(*rfc)
            .is_some_and(|peers| peers.len() > 1)
        {
            singleton_merges += 1;
        }
    }

    let mut gold_matters_of: HashMap<&str, Vec<&str>> = HashMap::new();
    for gold_matter in &truth.matters {
        for id in &gold_matter.emails {
            if let Some(rfc) = rfc_of.get(id.as_str()) {
                gold_matters_of
                    .entry(*rfc)
                    .or_default()
                    .push(gold_matter.id.as_str());
            }
        }
    }
    let mut cross_fusions = 0usize;
    let mut n_fusable = 0usize;
    for predicted in predicted_matters {
        let mut span: HashMap<&str, HashSet<&str>> = HashMap::new();
        for rfc in &predicted.emails {
            for gold_id in gold_matters_of.get(rfc.as_str()).into_iter().flatten() {
                span.entry(*gold_id).or_default().insert(rfc.as_str());
            }
        }
        let distinct: HashSet<&str> = span.values().flatten().copied().collect();
        if distinct.len() < 2 {
            continue;
        }
        n_fusable += 1;
        let sides: Vec<&HashSet<&str>> = span.values().collect();
        'pairs: for i in 0..sides.len() {
            for j in i + 1..sides.len() {
                if sides[i].is_disjoint(sides[j]) {
                    cross_fusions += 1;
                    break 'pairs;
                }
            }
        }
    }

    MattersLine {
        dash: false,
        email_view,
        matter_view,
        n_matters,
        singleton_merges,
        n_singletons,
        cross_fusions,
        n_fusable,
    }
}

// --- extraction -----------------------------------------------------------------

/// One shared resolution vocabulary: canonical names, declared
/// aliases, and the given-name forms the manifest's region scan
/// matches (people only — the key never mints org rows from a bare
/// first word, so the scorer must not resolve one either). The
/// scorer and the gold key accept the same forms — a bare "Sarah"
/// quote is a real mention because the key's greeting rows are
/// minted from exactly that form.
pub(super) fn build_alias_table(truth: &model::Truth) -> HashMap<String, Vec<&model::TruthEntity>> {
    let mut table: HashMap<String, Vec<&model::TruthEntity>> = HashMap::new();
    for entity in &truth.entities {
        let mut forms: HashSet<String> = HashSet::new();
        forms.insert(model::normalize_name(&entity.name));
        for alias in &entity.aliases {
            forms.insert(model::normalize_name(alias));
        }
        if entity.entity_type == "person" {
            if let Some(given) = crate::manifest::given_name_of(&entity.name) {
                forms.insert(model::normalize_name(given));
            }
        }
        for form in forms {
            table.entry(form).or_default().push(entity);
        }
    }
    for entities in table.values_mut() {
        entities.sort_by(|a, b| a.canonical_id.cmp(&b.canonical_id));
    }
    table
}

// Predicted mentions carry only a display string, so matching runs
// through the shared alias table joined to the truth rfc→email-id map.
// A form several entities share resolves to all of them, so one
// mention seeds one predicted pair per same-form entity.
fn score_extraction(predictions: &model::Predictions, truth: &model::Truth) -> ExtractionLine {
    let alias_table = build_alias_table(truth);

    let email_of_rfc: HashMap<&str, &str> = truth
        .emails
        .iter()
        .map(|e| (e.rfc_message_id.as_str(), e.id.as_str()))
        .collect();

    let gold: HashSet<(String, String)> = truth
        .entities
        .iter()
        .flat_map(|entity| {
            entity
                .mentioned_in
                .in_text()
                .into_iter()
                .map(move |email| (email.to_string(), entity.canonical_id.clone()))
        })
        .collect();

    let mut predicted_pairs: HashSet<(String, String)> = HashSet::new();
    let mut spurious = 0usize;
    let mut trap_spurious = 0usize;
    let mut predicted_prose = 0usize;
    let mut predicted_greeting = 0usize;
    let mut predicted_sign_off = 0usize;
    for mention in &predictions.mentions {
        let Some(rfc) = mention.message.as_deref() else {
            continue;
        };
        match mention.surface {
            Some(model::PredictedSurface::Prose) => predicted_prose += 1,
            Some(model::PredictedSurface::Greeting) => predicted_greeting += 1,
            Some(model::PredictedSurface::SignOff) => predicted_sign_off += 1,
            None => {}
        }
        let Some(entities) = alias_table.get(&model::normalize_name(&mention.name)) else {
            spurious += 1;
            continue;
        };
        let email = email_of_rfc.get(rfc).copied();
        for entity in entities {
            predicted_pairs.insert((
                email.unwrap_or(rfc).to_string(),
                entity.canonical_id.clone(),
            ));
        }
        let gold_mentioned = email.is_some_and(|email| {
            entities
                .iter()
                .any(|e| e.mentioned_in.in_text_contains(email))
        });
        if !gold_mentioned {
            spurious += 1;
            if entities.iter().any(|e| e.trap) {
                trap_spurious += 1;
            }
        }
    }

    let prose = surface_recall(truth.entities.iter(), |m| &m.prose, &predicted_pairs);
    let greeting = surface_recall(truth.entities.iter(), |m| &m.greeting, &predicted_pairs);
    let sign_off = surface_recall(truth.entities.iter(), |m| &m.sign_off, &predicted_pairs);
    let header_unscored = truth
        .entities
        .iter()
        .map(|e| e.mentioned_in.header.len())
        .sum();

    let correct = gold.intersection(&predicted_pairs).count();
    let n_predicted = predicted_pairs.len();
    let (_, _, f1) = set_prf1(&gold, &predicted_pairs);
    ExtractionLine {
        f1,
        correct,
        missed: gold.len() - correct,
        spurious,
        trap_spurious,
        n_gold: gold.len(),
        n_predicted,
        prose,
        greeting,
        sign_off,
        header_unscored,
        predicted_prose,
        predicted_greeting,
        predicted_sign_off,
    }
}

/// Gold rows on one surface and how many of their (email, entity)
/// pairs the predictions covered. Rows are counted per surface: a
/// pair gold on two surfaces counts in both breakdowns, so the
/// per-surface sums can exceed the headline's pair-level totals.
fn surface_recall<'a>(
    entities: impl Iterator<Item = &'a model::TruthEntity>,
    surface: impl Fn(&model::MentionSurfaces) -> &HashSet<String>,
    predicted: &HashSet<(String, String)>,
) -> SurfaceRecall {
    let mut tally = SurfaceRecall::default();
    for entity in entities {
        for email in surface(&entity.mentioned_in) {
            tally.gold += 1;
            if predicted.contains(&(email.clone(), entity.canonical_id.clone())) {
                tally.caught += 1;
            }
        }
    }
    tally
}

// --- resolution -----------------------------------------------------------------

#[derive(Default)]
struct CanonicalTally<'a> {
    occurrences: usize,
    resolved: usize,
    predicted_ids: HashSet<&'a str>,
}

fn cluster_id<'a>(ids: &mut HashMap<&'a str, u64>, next: &mut u64, key: &'a str) -> u64 {
    if let Some(id) = ids.get(key) {
        *id
    } else {
        let id = *next;
        *next += 1;
        ids.insert(key, id);
        id
    }
}

fn score_resolution(predictions: &model::Predictions, truth: &model::Truth) -> ResolutionLine {
    let Some(resolutions) = predictions.resolutions.as_deref() else {
        return ResolutionLine {
            dash: true,
            ..ResolutionLine::default()
        };
    };

    // One alias form can be bound differently per message, so the
    // resolution index keys by (message, normalized name) — distinct
    // bindings never overwrite each other. An alias occurrence prefers
    // the binding for its own email and falls back to the message-less
    // aggregate binding.
    let mut predicted_of: HashMap<(Option<String>, String), &str> = HashMap::new();
    for r in resolutions {
        predicted_of.insert(
            (
                r.mention.message.clone(),
                model::normalize_name(&r.mention.name),
            ),
            r.canonical_id.as_str(),
        );
    }

    let rfc_of: HashMap<&str, &str> = truth
        .emails
        .iter()
        .map(|e| (e.id.as_str(), e.rfc_message_id.as_str()))
        .collect();

    let mut cluster_ids: HashMap<&str, u64> = HashMap::new();
    let mut next_cluster_id = 0u64;
    let mut reference: Vec<Option<u64>> = Vec::new();
    let mut response: Vec<Option<u64>> = Vec::new();
    let mut multi_reference: Vec<Option<u64>> = Vec::new();
    let mut multi_response: Vec<Option<u64>> = Vec::new();
    let mut correct = 0usize;
    let mut tally_of_true: HashMap<&str, CanonicalTally> = HashMap::new();
    let mut trues_of_predicted: HashMap<&str, HashSet<&str>> = HashMap::new();

    for entity in &truth.entities {
        let true_id = entity.canonical_id.as_str();
        let ref_cluster = cluster_id(&mut cluster_ids, &mut next_cluster_id, true_id);
        let multi_alias = entity.aliases.len() >= 2;
        for alias in &entity.aliases {
            let alias_key = model::normalize_name(alias);
            // Occurrences ride the same scored scope as extraction:
            // in-text surfaces only, header excluded.
            for email in entity.mentioned_in.in_text() {
                let predicted = rfc_of
                    .get(email)
                    .and_then(|rfc| predicted_of.get(&(Some(rfc.to_string()), alias_key.clone())))
                    .or_else(|| predicted_of.get(&(None, alias_key.clone())))
                    .copied();
                let resp_cluster =
                    predicted.map(|id| cluster_id(&mut cluster_ids, &mut next_cluster_id, id));
                if resp_cluster == Some(ref_cluster) {
                    correct += 1;
                }
                reference.push(Some(ref_cluster));
                response.push(resp_cluster);
                if multi_alias {
                    multi_reference.push(Some(ref_cluster));
                    multi_response.push(resp_cluster);
                }
                let tally = tally_of_true.entry(true_id).or_default();
                tally.occurrences += 1;
                if let Some(predicted_id) = predicted {
                    tally.resolved += 1;
                    tally.predicted_ids.insert(predicted_id);
                    trues_of_predicted
                        .entry(predicted_id)
                        .or_default()
                        .insert(true_id);
                }
            }
        }
    }

    let n = reference.len();
    let false_merges = trues_of_predicted
        .values()
        .filter(|trues| trues.len() >= 2)
        .count();
    let missed_merges = tally_of_true
        .values()
        .filter(|t| t.resolved == t.occurrences && t.predicted_ids.len() >= 2)
        .count();
    let (_, _, b3) = b_cubed(&reference, &response);
    let (_, _, b3_no_singletons) = b_cubed(&multi_reference, &multi_response);

    ResolutionLine {
        dash: false,
        canonical_accuracy: ratio(correct, n),
        b3,
        b3_no_singletons,
        false_merges,
        missed_merges,
        n,
    }
}

// --- ask --------------------------------------------------------------------------
//
// Grading splits into two tiers derived from the answer's shape. The
// strict tier carries the headline: refusals (the outcome itself),
// counts (exact totals), projections — a sole name, a sole
// organization, or a joint name+organization pair whose rows must
// carry BOTH displays — typed values (same calendar day / exact
// number / trimmed verbatim text), and entity lists (exact display
// set). All of it reuses the same normalization conventions (trim,
// case-fold, collapse whitespace) and all of it is ALL-OR-NOTHING: an
// incomplete or partly-invented answer is wrong, never kinda-valid.
// These shapes grade strict only when the typed form is present: the
// string path has no way to check names or typed payloads, so
// formless records (older runs) fall to the recorded tier rather than
// grade silently wrong. Every other shape (email yields,
// record-valued lists, free prose) is recorded: reported
// expected-vs-actual in the card, zero score weight.
//
// The French-language pin sits beside grading, not inside it: the
// corpus's one French query (Q09) must carry form.lang "fr". The live
// router tags the question's language on every tool call, so a form
// whose tag says anything but "fr" is a real language-tagging
// regression, and scoring fails the run outright instead of grading
// around it. Unit tests cannot verify this — only a live run produces
// real forms. What the pin cannot check, it passes: formless asks
// (pre-form records) and forms without the lang field (records stored
// before the additive field existed).

/// The corpus's French query: the one query written in French, whose
/// typed answer form must carry the routed language tag. A guard test
/// checks this id against the frozen manifest, so a corpus shift that
/// moves the French query cannot silently disarm the pin.
pub const FRENCH_QUERY_ID: &str = "Q09";
pub const FRENCH_LANG: &str = "fr";

const LIST_MISMATCH: &str = "list_mismatch";

/// The French-language pin over one repeat's asks: Some(the observed
/// lang) when the French query's form fails the pin — it carries a
/// present tag other than "fr". None when the pin holds (form says
/// "fr") or cannot apply (no French-query ask, a formless ask, or a
/// form whose lang field is absent — a record stored before the
/// field existed).
pub fn french_lang_pin_failure(asks: &[model::PredictedAsk]) -> Option<String> {
    let form = asks
        .iter()
        .find(|ask| ask.query_id == FRENCH_QUERY_ID)?
        .form
        .as_ref()?;
    match form.lang.as_deref() {
        Some(FRENCH_LANG) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

const NO_MATCH_ANSWER: &str = "I don't have anything on that.";
const OUTCOME_NO_MATCH: &str = "no_match";
const NO_PATH_OUTCOMES: [&str; 3] = ["undecided", "unavailable", "no_tool"];

fn score_ask(predictions: &model::Predictions, truth: &model::Truth) -> (AskLine, usize) {
    let (verdicts, missed_refusals) = ask_verdicts(predictions, truth);
    let mut line = AskLine::default();
    for verdict in &verdicts {
        if verdict.strict {
            line.strict_total += 1;
        }
        if verdict.no_path {
            line.no_path += 1;
            continue;
        }
        if verdict.no_match_literal {
            line.no_match_literal += 1;
        }
        match verdict.graded {
            Some(true) => line.strict_correct += 1,
            Some(false) => {}
            None => line.recorded += 1,
        }
        if let Some(detail) = &verdict.list_detail {
            line.list_diagnostics.push(detail.clone());
        }
        if let Some(detail) = &verdict.value_detail {
            line.value_diagnostics.push(detail.clone());
        }
    }
    line.recorded_items = recorded_asks(predictions, truth, &verdicts);
    (line, missed_refusals)
}

/// The recorded tier's expected-vs-actual entries, one per non-strict
/// query in truth order. Expected renders the manifest's answer key;
/// actual is the repeat's rendered answer text. Pure; shared by the
/// card and any future machine reader so the section cannot drift from
/// the tier verdicts.
pub fn recorded_asks(
    predictions: &model::Predictions,
    truth: &model::Truth,
    verdicts: &[AskVerdict],
) -> Vec<RecordedAsk> {
    let answer_of_query: HashMap<&str, Option<&str>> = predictions
        .asks
        .iter()
        .map(|ask| (ask.query_id.as_str(), ask.answer.as_deref()))
        .collect();
    verdicts
        .iter()
        .filter(|verdict| !verdict.strict)
        .filter_map(|verdict| {
            let query = truth
                .queries
                .iter()
                .find(|query| query.query_id == verdict.query_id)?;
            Some(RecordedAsk {
                query_id: query.query_id.clone(),
                expected: expected_display(query),
                actual: answer_of_query
                    .get(query.query_id.as_str())
                    .copied()
                    .flatten()
                    .and_then(answer_display),
            })
        })
        .collect()
}

/// The recorded section's expected side: the answer key rendered
/// compactly for humans. Conventional single-key shapes render their
/// bare value; lists render their items capped; anything else renders
/// the compact JSON.
fn expected_display(query: &model::TruthQuery) -> String {
    let Some(json) = query.answer_json.as_ref() else {
        return EM_DASH.to_string();
    };
    if let Some(value) = json.get("value").and_then(serde_json::Value::as_str) {
        return value.to_string();
    }
    for key in ["email", "thread"] {
        if let Some(value) = json.get(key).and_then(serde_json::Value::as_str) {
            return value.to_string();
        }
    }
    if let Some(items) = json.get("list").and_then(serde_json::Value::as_array) {
        let rendered: Vec<String> = items
            .iter()
            .take(LIST_DISPLAY_CAP)
            .map(list_item_display)
            .collect();
        let ellipsis = if items.len() > LIST_DISPLAY_CAP {
            "…"
        } else {
            ""
        };
        return format!("{} items: {}{}", items.len(), rendered.join(", "), ellipsis);
    }
    json.to_string()
}

/// Recorded list items collapse single-key objects to their value
/// ({"entity":"P02"} → P02) and keep multi-key items as compact JSON.
fn list_item_display(item: &serde_json::Value) -> String {
    match item.as_object() {
        Some(object) if object.len() == 1 => match object.values().next() {
            Some(serde_json::Value::String(value)) => value.clone(),
            Some(value) => value.to_string(),
            None => String::new(),
        },
        _ => item.to_string(),
    }
}

const LIST_DISPLAY_CAP: usize = 5;
const EM_DASH: &str = "—";

/// One card line's worth of free text: control characters other than
/// whitespace are stripped, whitespace runs collapse to single spaces,
/// and the line caps at [`DISPLAY_LINE_CAP`] characters with an
/// ellipsis — the card stays one line per question and model- or
/// corpus-controlled text cannot inject terminal escapes (CWE-150).
pub const DISPLAY_LINE_CAP: usize = 120;

pub fn display_line(text: &str) -> String {
    let stripped: String = text
        .chars()
        .filter(|ch| !ch.is_control() || ch.is_whitespace())
        .collect();
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = collapsed.chars().take(DISPLAY_LINE_CAP).collect();
    if collapsed.chars().count() > DISPLAY_LINE_CAP {
        format!("{capped}…")
    } else {
        capped
    }
}

/// The recorded section's actual side: the rendered answer on one line,
/// whitespace-collapsed and capped.
fn answer_display(answer: &str) -> Option<String> {
    let rendered = display_line(answer);
    (!rendered.is_empty()).then_some(rendered)
}

/// One query's ask outcome, the unit [`AskLine`] aggregates. `strict`
/// marks the headline tier (refusal, count, name/org projection,
/// typed value, or entity list — the latter two only with a typed
/// form); `graded` is Some(pass) when an answer was actually graded
/// and None for the recorded tier; `no_path` wins over grading when
/// the ask never produced a gradeable answer path. `cause` is a
/// stable rationale code for humans (never-answered, no-path-outcome,
/// refusal-form, count-string, value-form, value_kind_mismatch, ...).
/// `list_detail` carries the graded list's set-difference diagnostics;
/// `value_detail` the graded value's expected-vs-observed line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskVerdict {
    pub query_id: String,
    pub strict: bool,
    pub graded: Option<bool>,
    pub no_path: bool,
    pub no_match_literal: bool,
    pub cause: String,
    pub list_detail: Option<ListDiagnostic>,
    pub value_detail: Option<ValueDiagnostic>,
}

/// Grade every truth query against its predicted ask, preserving the
/// card's exact counting order (strict shape first, no-path early
/// exit, then grading). Pure; shared by the card aggregator and the
/// JSON report path so per-question verdicts never drift from the
/// aggregate counters.
pub fn ask_verdicts(
    predictions: &model::Predictions,
    truth: &model::Truth,
) -> (Vec<AskVerdict>, usize) {
    let ask_of_query: HashMap<&str, &model::PredictedAsk> = predictions
        .asks
        .iter()
        .map(|a| (a.query_id.as_str(), a))
        .collect();
    let entity_of_id: HashMap<&str, &model::TruthEntity> = truth
        .entities
        .iter()
        .map(|e| (e.canonical_id.as_str(), e))
        .collect();

    let mut verdicts = Vec::new();
    let mut missed_refusals = 0usize;

    for query in &truth.queries {
        let ask = ask_of_query.get(query.query_id.as_str());
        // A drawer question with no ask row was never part of the
        // run's protocol (default runs lock the drawer away): it
        // grades as absent, not as a miss, so core-only records keep
        // their trend. A record that opted in carries the ask and
        // grades like any other question.
        if query.drawer && ask.is_none() {
            continue;
        }
        // Projection, value, and list shapes grade strict only when
        // the typed form is present — the string path has no way to
        // check names or typed payloads, so formless records (older
        // runs) fall to the recorded tier.
        let form_present = ask.is_some_and(|a| a.form.is_some());
        let strict = query.refusal
            || query.expected_count.is_some()
            || (query.is_projection() && form_present)
            || ((query.expected_value.is_some() || query.expected_list.is_some()) && form_present);
        let mut verdict = AskVerdict {
            query_id: query.query_id.clone(),
            strict,
            graded: None,
            no_path: false,
            no_match_literal: false,
            cause: String::new(),
            list_detail: None,
            value_detail: None,
        };
        let Some(ask) = ask.filter(|ask| ask.answered) else {
            verdict.no_path = true;
            verdict.cause = "never-answered".to_string();
            verdicts.push(verdict);
            continue;
        };
        if let Some(form) = ask.form.as_ref() {
            if NO_PATH_OUTCOMES.contains(&form.outcome.as_str()) {
                verdict.no_path = true;
                verdict.cause = "no-path-outcome".to_string();
                verdicts.push(verdict);
                continue;
            }
            if form.outcome == OUTCOME_NO_MATCH {
                verdict.no_match_literal = true;
            }
        } else if ask.answer.as_deref() == Some(NO_MATCH_ANSWER) {
            verdict.no_match_literal = true;
        }
        let (graded, cause_override, list_detail, value_detail) = match ask.form.as_ref() {
            Some(form) => grade_form_ask(form, query),
            None => (
                grade_string_ask(ask, query, &entity_of_id),
                None,
                None,
                None,
            ),
        };
        verdict.cause = cause_override
            .unwrap_or_else(|| ask_cause(query, ask.form.is_some()))
            .to_string();
        verdict.list_detail = list_detail;
        verdict.value_detail = value_detail;
        if let Some(passed) = graded {
            if !passed && query.refusal {
                missed_refusals += 1;
            }
            verdict.graded = Some(passed);
        }
        verdicts.push(verdict);
    }

    (verdicts, missed_refusals)
}

/// The cause code naming the grading path taken: the strict tier by
/// shape and surface, `recorded` for everything left ungraded.
fn ask_cause(query: &model::TruthQuery, has_form: bool) -> &'static str {
    if query.refusal {
        return if has_form {
            "refusal-form"
        } else {
            "refusal-string"
        };
    }
    if query.expected_count.is_some() {
        return if has_form {
            "count-form"
        } else {
            "count-string"
        };
    }
    match (
        query.expected_name.is_some(),
        query.expected_org.is_some(),
        has_form,
    ) {
        (true, false, true) => "name-form",
        (false, true, true) => "org-form",
        (true, true, true) => "pair-form",
        _ => "recorded",
    }
}

/// Grades one answered ask from its typed form. None = ungraded
/// (recorded tier). The second element carries the cause override for
/// the paths whose code names the failure detail (typed values,
/// entity lists); every other path keeps its `ask_cause` name on both
/// pass and fail.
fn grade_form_ask(
    form: &model::AskForm,
    query: &model::TruthQuery,
) -> (
    Option<bool>,
    Option<&'static str>,
    Option<ListDiagnostic>,
    Option<ValueDiagnostic>,
) {
    if query.refusal {
        // Refusal satisfaction is the outcome itself.
        return (Some(form.outcome == OUTCOME_NO_MATCH), None, None, None);
    }
    if let Some(expected) = query.expected_count {
        return (
            Some(
                form.counts
                    .as_ref()
                    .is_some_and(|counts| counts.total == expected),
            ),
            None,
            None,
            None,
        );
    }
    if let Some(expected) = &query.expected_value {
        return match grade_form_value(form, expected) {
            Ok(()) => (Some(true), Some("value-form"), None, None),
            Err(cause) => (
                Some(false),
                Some(cause),
                None,
                Some(value_diagnostic(query, expected, form)),
            ),
        };
    }
    if let Some(expected) = &query.expected_list {
        let detail = grade_form_list(query, form, expected);
        let passed = detail.is_none();
        return (
            Some(passed),
            Some(if passed { "list-form" } else { LIST_MISMATCH }),
            detail,
            None,
        );
    }
    let expected = query.expected_displays();
    if expected.is_empty() {
        return (None, None, None, None);
    }
    (Some(rows_match_displays(form, &expected)), None, None, None)
}

/// The failing value question's diagnostic line: the gold kind and
/// payload beside the form's observed kind and payload (None when the
/// form carried no typed value). Never graded — the verdict above
/// already decided.
fn value_diagnostic(
    query: &model::TruthQuery,
    expected: &model::TypedGold,
    form: &model::AskForm,
) -> ValueDiagnostic {
    ValueDiagnostic {
        query_id: query.query_id.clone(),
        expected: gold_display(expected),
        observed: form.value.as_ref().map(observed_value_display),
    }
}

fn gold_display(gold: &model::TypedGold) -> String {
    match gold {
        model::TypedGold::Date(day) => format!("date {day}"),
        model::TypedGold::Number(number) => format!("number {number}"),
        model::TypedGold::Text(text) => format!(
            "text {}",
            answer_display(text).unwrap_or_else(|| EM_DASH.to_string())
        ),
    }
}

fn observed_value_display(value: &model::AskFormValue) -> String {
    let payload = match value.kind.as_deref() {
        Some("date") => value.date.clone(),
        Some("number") => value.number.map(|number| number.to_string()),
        Some("text") => value.text.clone(),
        _ => None,
    };
    let kind = value.kind.as_deref().unwrap_or(EM_DASH);
    match payload {
        Some(payload) => format!(
            "{kind} {}",
            answer_display(&payload).unwrap_or_else(|| EM_DASH.to_string())
        ),
        None => format!("{kind} {EM_DASH}"),
    }
}

/// All-or-nothing typed-value grading: the form must carry a value of
/// the gold's kind with an exactly matching payload. A date must land
/// on the same calendar day, a number must be exactly equal (zero
/// tolerance), a text must be the verbatim quote after trimming.
/// Anything else — missing value, wrong kind, off-by-a-hair payload —
/// is a wrong answer, never a partial one.
fn grade_form_value(
    form: &model::AskForm,
    expected: &model::TypedGold,
) -> Result<(), &'static str> {
    const VALUE_KIND_MISMATCH: &str = "value_kind_mismatch";
    const VALUE_MISMATCH: &str = "value_mismatch";
    let Some(value) = form.value.as_ref() else {
        return Err(VALUE_MISMATCH);
    };
    match expected {
        model::TypedGold::Date(expected_day) => {
            if value.kind.as_deref() != Some("date") {
                return Err(VALUE_KIND_MISMATCH);
            }
            let same_day = |raw: &str| chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
            match (
                value.date.as_deref().and_then(same_day),
                same_day(expected_day),
            ) {
                (Some(observed), Some(expected)) if observed == expected => Ok(()),
                _ => Err(VALUE_MISMATCH),
            }
        }
        model::TypedGold::Number(expected) => match value.number {
            Some(observed) if value.kind.as_deref() == Some("number") && observed == *expected => {
                Ok(())
            }
            Some(_) if value.kind.as_deref() != Some("number") => Err(VALUE_KIND_MISMATCH),
            _ => Err(VALUE_MISMATCH),
        },
        model::TypedGold::Text(expected) => match &value.text {
            Some(observed)
                if value.kind.as_deref() == Some("text") && observed.trim() == expected.trim() =>
            {
                Ok(())
            }
            Some(_) if value.kind.as_deref() != Some("text") => Err(VALUE_KIND_MISMATCH),
            _ => Err(VALUE_MISMATCH),
        },
    }
}

/// Exact set grading for a list gold, plus the failure diagnostics:
/// the rows' senderDisplay set must equal the gold display-name set —
/// nothing missing, nothing invented, order and duplicates
/// irrelevant. Some(detail) = the answer was wrong and here is the
/// set difference; None = exact match.
fn grade_form_list(
    query: &model::TruthQuery,
    form: &model::AskForm,
    expected_names: &[String],
) -> Option<ListDiagnostic> {
    let expected: BTreeSet<String> = expected_names
        .iter()
        .map(|name| model::normalize_name(name))
        .collect();
    let got: BTreeSet<String> = form
        .rows
        .iter()
        .filter_map(|row| row.sender_display.as_deref())
        .map(model::normalize_name)
        .collect();
    if expected == got {
        return None;
    }
    Some(ListDiagnostic {
        query_id: query.query_id.clone(),
        got: got.len(),
        expected: expected.len(),
        missed: expected.difference(&got).cloned().collect(),
        invented: got.difference(&expected).cloned().collect(),
    })
}

/// Grades one answered formless ask with the string heuristics.
/// None = ungraded (recorded tier).
fn grade_string_ask(
    ask: &model::PredictedAsk,
    query: &model::TruthQuery,
    entity_of_id: &HashMap<&str, &model::TruthEntity>,
) -> Option<bool> {
    let answer = ask.answer.as_deref().unwrap_or("");
    if query.refusal {
        return Some(refusal_matches(answer, query, entity_of_id));
    }
    query
        .expected_count
        .map(|expected| first_digit_run(answer) == Some(expected))
}

/// Set-based display grading shared by every projection shape: the
/// rows' senderDisplay set must equal the expected display set — order
/// and duplicates collapse, both sides normalized. A joint name+org
/// pair needs BOTH displays present, so a half-match fails.
fn rows_match_displays(form: &model::AskForm, expected: &[String]) -> bool {
    let displays: Vec<String> = form
        .rows
        .iter()
        .filter_map(|row| row.sender_display.as_deref())
        .map(model::normalize_name)
        .collect();
    lists_equal_as_sets(expected, &displays)
}

fn refusal_matches(
    answer: &str,
    query: &model::TruthQuery,
    entity_of_id: &HashMap<&str, &model::TruthEntity>,
) -> bool {
    let Some(entity) = query
        .answer_json
        .as_ref()
        .and_then(|json| json.get("entity"))
        .and_then(|entity| entity.as_str())
        .and_then(|id| entity_of_id.get(id))
    else {
        return false;
    };
    let normalized = model::normalize_name(answer);
    std::iter::once(entity.name.as_str())
        .chain(entity.aliases.iter().map(String::as_str))
        .map(model::normalize_name)
        .any(|candidate| normalized == format!("i don't have any messages with {candidate}."))
}

// Count answers pass only when the leading number is the expected one:
// later digit runs ("3 messages (last 7 days)") are decoration, not
// candidates.
fn first_digit_run(answer: &str) -> Option<i64> {
    answer
        .split(|ch: char| !ch.is_ascii_digit())
        .find(|run| !run.is_empty())
        .and_then(|run| run.parse::<i64>().ok())
}

// --- trust ----------------------------------------------------------------------

fn score_trust(
    extraction: &ExtractionLine,
    resolution: &ResolutionLine,
    missed_refusals: usize,
) -> TrustLine {
    TrustLine {
        trap_inventions: extraction.trap_spurious,
        missed_refusals,
        false_merges: resolution.false_merges,
    }
}

// --- fact agreement ---------------------------------------------------------

/// The typed payload a stored fact offers for comparison under its
/// kind: deadline → its ISO date, amount → its canonical number,
/// promise/status → the verbatim text. None means the fact named the
/// kind but never typed its value — present, wrong type.
fn comparable_value(fact: &model::PredictedFact, kind: &str) -> Option<model::TypedGold> {
    match kind {
        "deadline" => fact.value_date.clone().map(model::TypedGold::Date),
        "amount" => fact
            .value_number
            .as_deref()
            .and_then(|number| number.parse::<f64>().ok())
            .filter(|number| number.is_finite())
            .map(model::TypedGold::Number),
        _ => Some(model::TypedGold::Text(fact.value.clone())),
    }
}

pub(super) fn ws_normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether one evidence span is a whitespace-normalized substring of
/// the email's body. Callers must pass a body that exists: a gold row
/// without one is a grading error, never a vacuous pass.
fn evidence_in_body(span: &str, body: &str) -> bool {
    ws_normalize(body).contains(&ws_normalize(span))
}

fn fact_kind_line_mut<'a>(line: &'a mut FactsLine, kind: &str) -> &'a mut FactKindLine {
    match kind {
        "deadline" => &mut line.deadline,
        "amount" => &mut line.amount,
        "promise" => &mut line.promise,
        "status" => &mut line.status,
        _ => unreachable!("fact gold kinds are pre-mapped to the four graded kinds"),
    }
}

fn score_facts(predictions: &model::Predictions, truth: &model::Truth) -> FactsLine {
    let mut line = FactsLine {
        dash: truth.fact_gold.rows.is_empty(),
        ..FactsLine::default()
    };
    if line.dash {
        return line;
    }
    let email_of_rfc: HashMap<&str, &str> = truth
        .emails
        .iter()
        .map(|email| (email.rfc_message_id.as_str(), email.id.as_str()))
        .collect();
    let mut graded_by_email: HashMap<&str, Vec<&model::PredictedFact>> = HashMap::new();
    for fact in &predictions.facts {
        if matches!(
            fact.kind.as_str(),
            "deadline" | "amount" | "promise" | "status"
        ) {
            if let Some(email_id) = email_of_rfc.get(fact.message.as_str()) {
                graded_by_email.entry(email_id).or_default().push(fact);
            }
        }
    }
    let no_facts: Vec<&model::PredictedFact> = Vec::new();
    let mut gold_covered: HashSet<(&str, &str)> = HashSet::new();

    for row in &truth.fact_gold.rows {
        let Some(kind) = row.kind.as_deref() else {
            continue;
        };
        let kind_line = fact_kind_line_mut(&mut line, kind);
        kind_line.gold += 1;
        gold_covered.insert((row.email_id.as_str(), kind));
        let on_email = graded_by_email
            .get(row.email_id.as_str())
            .unwrap_or(&no_facts);
        if on_email.is_empty() {
            kind_line.recall_miss += 1;
            continue;
        }
        let kind_facts: Vec<&&model::PredictedFact> =
            on_email.iter().filter(|fact| fact.kind == kind).collect();
        if kind_facts.is_empty() {
            kind_line.structure += 1;
            continue;
        }
        let comparable: Vec<Vec<model::TypedGold>> = kind_facts
            .iter()
            .map(|fact| comparable_value(fact, kind).into_iter().collect())
            .collect();
        let exact: Vec<&&model::PredictedFact> = kind_facts
            .iter()
            .zip(&comparable)
            .filter(|(_, values)| values.contains(&row.gold))
            .map(|(fact, _)| *fact)
            .collect();
        if exact.is_empty() {
            kind_line.recall_hits += 1;
            if comparable.iter().all(|values| values.is_empty()) {
                kind_line.structure += 1;
            } else {
                kind_line.value_miss += 1;
            }
            continue;
        }
        kind_line.recall_hits += 1;
        kind_line.exact_value += 1;
        let body = truth
            .fact_gold
            .bodies
            .get(row.email_id.as_str())
            .map(String::as_str);
        match body {
            Some(body) => {
                if exact.iter().any(|fact| {
                    fact.evidence
                        .iter()
                        .any(|span| evidence_in_body(span, body))
                }) {
                    kind_line.evidence_ok += 1;
                } else {
                    kind_line.evidence_miss += 1;
                }
            }
            None => {
                kind_line.evidence_miss += 1;
                if line.grading_error.is_none() {
                    line.grading_error = Some(format!(
                        "gold row {}/{}/{} has no corpus body — the evidence audit cannot run",
                        row.email_id, row.key, row.position
                    ));
                }
            }
        }
    }

    line.extraneous = predictions
        .facts
        .iter()
        .filter(|fact| {
            matches!(
                fact.kind.as_str(),
                "deadline" | "amount" | "promise" | "status"
            ) && !gold_covered.contains(&(
                email_of_rfc
                    .get(fact.message.as_str())
                    .copied()
                    .unwrap_or(""),
                fact.kind.as_str(),
            )) && email_of_rfc.contains_key(fact.message.as_str())
        })
        .filter(|fact| {
            let email_id = email_of_rfc[fact.message.as_str()];
            // A fact on an email with no body cannot be audited and is
            // not counted — the diagnostic never assumes a pass.
            truth.fact_gold.bodies.get(email_id).is_some_and(|body| {
                fact.evidence
                    .iter()
                    .any(|span| evidence_in_body(span, body))
            })
        })
        .count();
    line
}

/// Whether the facts card is at its perfect value: every gold row
/// recalled, exact, and evidence-audited, nothing in any failure
/// bucket, nothing extraneous. The oracle self-test's facts clause.
pub fn facts_perfect(line: &FactsLine) -> bool {
    !line.dash
        && line.grading_error.is_none()
        && [&line.deadline, &line.amount, &line.promise, &line.status]
            .iter()
            .all(|kind| {
                kind.gold == kind.evidence_ok
                    && kind.recall_miss == 0
                    && kind.structure == 0
                    && kind.value_miss == 0
                    && kind.evidence_miss == 0
            })
        && line.extraneous == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "example.test";

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn truth_email(id: &str, class: &str, thread_id: &str) -> model::TruthEmail {
        model::TruthEmail {
            id: id.to_string(),
            rfc_message_id: format!("{id}@{DOMAIN}"),
            class: class.to_string(),
            flags: model::Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false,
            },
            thread_id: thread_id.to_string(),
        }
    }

    fn truth_thread(id: &str, kind: &str, email_ids: &[&str]) -> model::TruthThread {
        model::TruthThread {
            id: id.to_string(),
            kind: kind.to_string(),
            emails: email_ids.iter().map(|e| e.to_string()).collect(),
        }
    }

    fn truth_fixture(
        emails: Vec<model::TruthEmail>,
        threads: Vec<model::TruthThread>,
        matters: Vec<model::TruthMatter>,
    ) -> model::Truth {
        model::Truth {
            scenario_id: "scenario".to_string(),
            world_hash: String::new(),
            manifest_sha256: String::new(),
            emails,
            threads,
            matters,
            entities: vec![],
            queries: vec![],
            fact_gold: model::FactGold::default(),
        }
    }

    fn predicted(id: &str, conversation_id: i64, class: Option<&str>) -> model::PredictedMessage {
        model::PredictedMessage {
            rfc_message_id: format!("{id}@{DOMAIN}"),
            conversation_id,
            class: class.map(str::to_string),
            flags: None,
        }
    }

    fn predicted_with_flags(
        id: &str,
        conversation_id: i64,
        class: Option<&str>,
        flags: Option<model::Flags>,
    ) -> model::PredictedMessage {
        model::PredictedMessage {
            rfc_message_id: format!("{id}@{DOMAIN}"),
            conversation_id,
            class: class.map(str::to_string),
            flags,
        }
    }

    fn predictions(
        messages: Vec<model::PredictedMessage>,
        matters: Option<Vec<model::PredictedMatter>>,
    ) -> model::Predictions {
        model::Predictions {
            messages,
            mentions: vec![],
            matters,
            resolutions: None,
            asks: vec![],
            facts: Vec::new(),
        }
    }

    fn email_set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    fn rfc_set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| format!("{id}@{DOMAIN}")).collect()
    }

    fn class_f1(line: &ClassificationLine, class: &str) -> f64 {
        line.per_class_f1
            .iter()
            .find(|(name, _)| name.as_str() == class)
            .map(|(_, f1)| *f1)
            .unwrap_or_else(|| panic!("no f1 line for class {class}"))
    }

    #[test]
    fn classification_dash_when_no_classes() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "newsletter", "t1"),
            ],
            vec![truth_thread("t1", "chain", &["a", "b"])],
            vec![],
        );
        let preds = predictions(vec![predicted("a", 1, None), predicted("b", 1, None)], None);
        let line = score(&preds, &truth).classification;
        assert!(line.dash);
        assert_eq!(line.n, 0);
    }

    #[test]
    fn classification_scored_known_values() {
        let truth = truth_fixture(
            vec![
                truth_email("p1", "personal", "t1"),
                truth_email("p2", "personal", "t1"),
                truth_email("nl", "newsletter", "t2"),
                truth_email("tx", "transactional", "t3"),
            ],
            vec![
                truth_thread("t1", "chain", &["p1", "p2"]),
                truth_thread("t2", "singleton", &["nl"]),
                truth_thread("t3", "singleton", &["tx"]),
            ],
            vec![],
        );
        let preds = predictions(
            vec![
                predicted("p1", 1, Some("personal")),
                predicted("p2", 2, Some("personal")),
                predicted("nl", 3, Some("personal")),
                predicted("tx", 4, Some("transactional")),
            ],
            None,
        );
        let line = score(&preds, &truth).classification;
        assert!(!line.dash);
        assert_eq!(line.n, 4);
        close(line.accuracy, 0.75);
        close(class_f1(&line, "personal"), 0.8);
        close(class_f1(&line, "transactional"), 1.0);
    }

    #[test]
    fn classification_flag_mismatch_halves_flag_accuracy_only() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "singleton", &["a"]),
                truth_thread("t2", "singleton", &["b"]),
            ],
            vec![],
        );
        let matching = model::Flags {
            is_mailing_list: false,
            is_otp: false,
            spam: false,
        };
        let flipped = model::Flags {
            is_mailing_list: false,
            is_otp: false,
            spam: true,
        };
        let preds = predictions(
            vec![
                predicted_with_flags("a", 1, Some("personal"), Some(matching)),
                predicted_with_flags("b", 2, Some("personal"), Some(flipped)),
            ],
            None,
        );
        let line = score(&preds, &truth).classification;
        close(line.accuracy, 1.0);
        close(class_f1(&line, "personal"), 1.0);
        close(line.flag_accuracy.expect("both sides carry flags"), 0.5);
    }

    #[test]
    fn threading_perfect_grouping() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
                truth_email("c", "personal", "t2"),
                truth_email("d", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "chain", &["a", "b"]),
                truth_thread("t2", "chain", &["c", "d"]),
            ],
            vec![],
        );
        let preds = predictions(
            vec![
                predicted("a", 10, Some("personal")),
                predicted("b", 10, Some("personal")),
                predicted("c", 20, Some("personal")),
                predicted("d", 20, Some("personal")),
            ],
            None,
        );
        let line = score(&preds, &truth).threading;
        close(line.ami, 1.0);
        close(line.ari, 1.0);
        assert_eq!(line.cluster_count, 2);
        close(line.mean_cluster_size, 2.0);
        assert_eq!(line.singleton_merges, 0);
        assert_eq!(line.n_emails, 4);
    }

    #[test]
    fn threading_known_split() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
                truth_email("c", "personal", "t2"),
                truth_email("d", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "chain", &["a", "b"]),
                truth_thread("t2", "chain", &["c", "d"]),
            ],
            vec![],
        );
        let preds = predictions(
            vec![
                predicted("a", 10, Some("personal")),
                predicted("b", 10, Some("personal")),
                predicted("c", 10, Some("personal")),
                predicted("d", 20, Some("personal")),
            ],
            None,
        );
        let line = score(&preds, &truth).threading;
        assert_eq!(line.ari, 0.0);
        assert_eq!(line.singleton_merges, 0);
        let truth_labels = vec![
            "t1".to_string(),
            "t1".to_string(),
            "t2".to_string(),
            "t2".to_string(),
        ];
        let predicted_labels = vec![
            "10".to_string(),
            "10".to_string(),
            "10".to_string(),
            "20".to_string(),
        ];
        close(
            line.ami,
            adjusted_mutual_information(&truth_labels, &predicted_labels),
        );
    }

    #[test]
    fn threading_singleton_merge_counted() {
        let truth = truth_fixture(
            vec![
                truth_email("e", "personal", "te"),
                truth_email("f", "personal", "tf"),
                truth_email("g", "personal", "tf"),
            ],
            vec![
                truth_thread("te", "singleton", &["e"]),
                truth_thread("tf", "chain", &["f", "g"]),
            ],
            vec![],
        );
        let preds = predictions(
            vec![
                predicted("e", 7, Some("personal")),
                predicted("f", 7, Some("personal")),
                predicted("g", 7, Some("personal")),
            ],
            None,
        );
        let line = score(&preds, &truth).threading;
        assert_eq!(line.singleton_merges, 1);
    }

    #[test]
    fn matters_dash_when_none() {
        let truth = truth_fixture(
            vec![truth_email("a", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["a"])],
            vec![model::TruthMatter {
                id: "m1".to_string(),
                emails: email_set(&["a"]),
            }],
        );
        let preds = predictions(vec![predicted("a", 1, Some("personal"))], None);
        let line = score(&preds, &truth).matters;
        assert!(line.dash);
        assert_eq!(line.n_matters, 0);
        close(line.email_view.0, 0.0);
        close(line.matter_view.0, 0.0);
    }

    #[test]
    fn matters_perfect() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
            ],
            vec![truth_thread("t1", "chain", &["a", "b"])],
            vec![model::TruthMatter {
                id: "m1".to_string(),
                emails: email_set(&["a", "b"]),
            }],
        );
        let preds = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
            ],
            Some(vec![model::PredictedMatter {
                key: "m1".to_string(),
                emails: rfc_set(&["a", "b"]),
            }]),
        );
        let line = score(&preds, &truth).matters;
        assert!(!line.dash);
        let (p, r, f) = line.email_view;
        close(p, 1.0);
        close(r, 1.0);
        close(f, 1.0);
        let (p, r, f) = line.matter_view;
        close(p, 1.0);
        close(r, 1.0);
        close(f, 1.0);
        assert_eq!(line.n_matters, 1);
    }

    /// The regression this gauge once had: gold ids and pipeline ids
    /// live in different namespaces, so a label-set comparison can
    /// never match. Perfect grouping under a foreign key must score a
    /// perfect email view.
    #[test]
    fn matters_email_view_scores_grouping_not_labels() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
            ],
            vec![truth_thread("t1", "chain", &["a", "b"])],
            vec![model::TruthMatter {
                id: "M01".to_string(),
                emails: email_set(&["a", "b"]),
            }],
        );
        let preds = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
            ],
            Some(vec![model::PredictedMatter {
                key: "1099511627778".to_string(),
                emails: rfc_set(&["a", "b"]),
            }]),
        );
        let line = score(&preds, &truth).matters;
        let (p, r, f) = line.email_view;
        close(p, 1.0);
        close(r, 1.0);
        close(f, 1.0);
    }

    /// Gold-empty emails clustered into one noise matter sit with the
    /// wrong companions: precision falls, recall cannot (each is with
    /// itself). Left alone — singleton against singleton — scores
    /// perfect.
    #[test]
    fn matters_email_view_punishes_noise_companions() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t2"),
                truth_email("c", "personal", "t3"),
            ],
            vec![
                truth_thread("t1", "singleton", &["a"]),
                truth_thread("t2", "singleton", &["b"]),
                truth_thread("t3", "singleton", &["c"]),
            ],
            vec![],
        );
        let preds = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 2, Some("personal")),
                predicted("c", 3, Some("personal")),
            ],
            Some(vec![model::PredictedMatter {
                key: "x".to_string(),
                emails: rfc_set(&["a", "b", "c"]),
            }]),
        );
        let (p, r, f) = score(&preds, &truth).matters.email_view;
        close(p, 1.0 / 3.0);
        close(r, 1.0);
        close(f, 0.5);
    }

    /// One gold matter split into singletons: every email sits with a
    /// subset of its rightful peers — perfect precision, half recall.
    /// The mirror image (two gold matters merged into one prediction)
    /// lands on precision instead.
    #[test]
    fn matters_email_view_punishes_split_and_merge() {
        let split_truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
            ],
            vec![truth_thread("t1", "chain", &["a", "b"])],
            vec![model::TruthMatter {
                id: "m1".to_string(),
                emails: email_set(&["a", "b"]),
            }],
        );
        let split_preds = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
            ],
            Some(vec![
                model::PredictedMatter {
                    key: "x".to_string(),
                    emails: rfc_set(&["a"]),
                },
                model::PredictedMatter {
                    key: "y".to_string(),
                    emails: rfc_set(&["b"]),
                },
            ]),
        );
        let (p, r, f) = score(&split_preds, &split_truth).matters.email_view;
        close(p, 1.0);
        close(r, 0.5);
        close(f, 2.0 / 3.0);

        let merge_truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
                truth_email("c", "personal", "t2"),
                truth_email("d", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "chain", &["a", "b"]),
                truth_thread("t2", "chain", &["c", "d"]),
            ],
            vec![
                model::TruthMatter {
                    id: "m1".to_string(),
                    emails: email_set(&["a", "b"]),
                },
                model::TruthMatter {
                    id: "m2".to_string(),
                    emails: email_set(&["c", "d"]),
                },
            ],
        );
        let merge_preds = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
                predicted("c", 2, Some("personal")),
                predicted("d", 2, Some("personal")),
            ],
            Some(vec![model::PredictedMatter {
                key: "x".to_string(),
                emails: rfc_set(&["a", "b", "c", "d"]),
            }]),
        );
        let (p, r, f) = score(&merge_preds, &merge_truth).matters.email_view;
        close(p, 0.5);
        close(r, 1.0);
        close(f, 2.0 / 3.0);
    }

    /// The named rulebook counters. A gold one-email matter kept to
    /// itself is not merged; absorbed into a bigger predicted
    /// gathering it is — and the at-risk population counts every gold
    /// singleton, decided or not.
    #[test]
    fn matters_singleton_merge_counter() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
                truth_email("s", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "chain", &["a", "b"]),
                truth_thread("t2", "singleton", &["s"]),
            ],
            vec![
                model::TruthMatter {
                    id: "m1".to_string(),
                    emails: email_set(&["a", "b"]),
                },
                model::TruthMatter {
                    id: "m2".to_string(),
                    emails: email_set(&["s"]),
                },
            ],
        );
        let kept = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
                predicted("s", 2, Some("personal")),
            ],
            Some(vec![
                model::PredictedMatter {
                    key: "x".to_string(),
                    emails: rfc_set(&["a", "b"]),
                },
                model::PredictedMatter {
                    key: "y".to_string(),
                    emails: rfc_set(&["s"]),
                },
            ]),
        );
        let line = score(&kept, &truth).matters;
        assert_eq!((line.singleton_merges, line.n_singletons), (0, 1));

        let absorbed = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
                predicted("s", 2, Some("personal")),
            ],
            Some(vec![model::PredictedMatter {
                key: "x".to_string(),
                emails: rfc_set(&["a", "b", "s"]),
            }]),
        );
        let line = score(&absorbed, &truth).matters;
        assert_eq!((line.singleton_merges, line.n_singletons), (1, 1));

        // A gold singleton whose email is dual-linked into another
        // matter can never sit alone under per-conversation
        // prediction — unmeasurable, out of both counts.
        let mut dual_truth = truth;
        dual_truth.matters[0].emails = email_set(&["a", "s"]);
        let line = score(&kept, &dual_truth).matters;
        assert_eq!((line.singleton_merges, line.n_singletons), (0, 0));
    }

    /// A predicted matter spanning two gold matters fuses — unless a
    /// single gold email legitimately bridges them (dual membership),
    /// in which case the span is correct filing. A gathering of
    /// strangers with no second gold matter is never fusable.
    #[test]
    fn matters_cross_fusion_counter() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t2"),
                truth_email("d", "personal", "t3"),
                truth_email("n", "personal", "t4"),
            ],
            vec![
                truth_thread("t1", "chain", &["a"]),
                truth_thread("t2", "chain", &["b"]),
                truth_thread("t3", "chain", &["d"]),
                truth_thread("t4", "chain", &["n"]),
            ],
            vec![
                model::TruthMatter {
                    id: "m1".to_string(),
                    emails: email_set(&["a", "d"]),
                },
                model::TruthMatter {
                    id: "m2".to_string(),
                    emails: email_set(&["b"]),
                },
            ],
        );
        let fused = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 2, Some("personal")),
                predicted("d", 3, Some("personal")),
                predicted("n", 4, Some("personal")),
            ],
            Some(vec![
                model::PredictedMatter {
                    key: "x".to_string(),
                    emails: rfc_set(&["a", "b"]),
                },
                model::PredictedMatter {
                    key: "y".to_string(),
                    emails: rfc_set(&["d", "n"]),
                },
            ]),
        );
        let line = score(&fused, &truth).matters;
        // x holds m1's a and m2's b with no bridge: fused. y holds
        // m1's d plus a stranger: not fusable.
        assert_eq!((line.cross_fusions, line.n_fusable), (1, 1));

        // The dual-linked bridge: gold gives d membership in both
        // m1 and m2, so a predicted matter of d and b spans m1+m2
        // through a shared email — correct filing, not a fusion.
        let mut bridged_truth = truth;
        bridged_truth.matters[1].emails = email_set(&["b", "d"]);
        let bridged = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 2, Some("personal")),
                predicted("d", 3, Some("personal")),
                predicted("n", 4, Some("personal")),
            ],
            Some(vec![
                model::PredictedMatter {
                    key: "x".to_string(),
                    emails: rfc_set(&["a"]),
                },
                model::PredictedMatter {
                    key: "y".to_string(),
                    emails: rfc_set(&["b", "d"]),
                },
                model::PredictedMatter {
                    key: "z".to_string(),
                    emails: rfc_set(&["n"]),
                },
            ]),
        );
        let line = score(&bridged, &bridged_truth).matters;
        assert_eq!((line.cross_fusions, line.n_fusable), (0, 1));
    }

    /// An email belonging to two gold matters carries the union of
    /// both peer sets; a prediction covering exactly that union scores
    /// perfect for the shared email and pays precision on the wings.
    #[test]
    fn matters_email_view_unions_dual_membership() {
        let truth = truth_fixture(
            vec![
                truth_email("a", "personal", "t1"),
                truth_email("b", "personal", "t1"),
                truth_email("c", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "chain", &["a", "b"]),
                truth_thread("t2", "singleton", &["c"]),
            ],
            vec![
                model::TruthMatter {
                    id: "m1".to_string(),
                    emails: email_set(&["a", "b"]),
                },
                model::TruthMatter {
                    id: "m2".to_string(),
                    emails: email_set(&["a", "c"]),
                },
            ],
        );
        let preds = predictions(
            vec![
                predicted("a", 1, Some("personal")),
                predicted("b", 1, Some("personal")),
                predicted("c", 2, Some("personal")),
            ],
            Some(vec![model::PredictedMatter {
                key: "x".to_string(),
                emails: rfc_set(&["a", "b", "c"]),
            }]),
        );
        let (p, r, f) = score(&preds, &truth).matters.email_view;
        // a: {a,b,c} vs {a,b,c} → 1.0; b and c: gold {a,b}/{a,c} vs
        // {a,b,c} → P 2/3, R 1, F 0.8.
        close(p, (1.0 + 2.0 / 3.0 + 2.0 / 3.0) / 3.0);
        close(r, 1.0);
        close(f, (1.0 + 0.8 + 0.8) / 3.0);
    }

    fn truth_entity(
        id: &str,
        name: &str,
        aliases: &[&str],
        trap: bool,
        mentioned_in_prose: &[&str],
    ) -> model::TruthEntity {
        model::TruthEntity {
            canonical_id: id.to_string(),
            entity_type: "person".to_string(),
            name: name.to_string(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            trap,
            mentioned_in: prose_surfaces(mentioned_in_prose),
        }
    }

    /// Gold on the prose surface only; tests needing more surfaces
    /// build `MentionSurfaces` directly.
    fn prose_surfaces(emails: &[&str]) -> model::MentionSurfaces {
        model::MentionSurfaces {
            prose: email_set(emails),
            ..model::MentionSurfaces::default()
        }
    }

    fn mention(message: Option<&str>, name: &str) -> model::PredictedMention {
        mention_on(message, name, model::PredictedSurface::Greeting)
    }

    fn mention_on(
        message: Option<&str>,
        name: &str,
        surface: model::PredictedSurface,
    ) -> model::PredictedMention {
        model::PredictedMention {
            message: message.map(str::to_string),
            name: name.to_string(),
            surface: Some(surface),
        }
    }

    fn resolution_in(
        message: Option<&str>,
        name: &str,
        canonical_id: &str,
    ) -> model::PredictedResolution {
        model::PredictedResolution {
            mention: mention(message, name),
            canonical_id: canonical_id.to_string(),
        }
    }

    fn resolution(name: &str, canonical_id: &str) -> model::PredictedResolution {
        resolution_in(None, name, canonical_id)
    }

    fn ask(query_id: &str, answer: Option<&str>, answered: bool) -> model::PredictedAsk {
        model::PredictedAsk {
            query_id: query_id.to_string(),
            answer: answer.map(str::to_string),
            answered,
            form: None,
        }
    }

    fn ask_form(query_id: &str, form: model::AskForm) -> model::PredictedAsk {
        model::PredictedAsk {
            query_id: query_id.to_string(),
            answer: Some("rendered answer text".to_string()),
            answered: true,
            form: Some(form),
        }
    }

    fn form(outcome: &str) -> model::AskForm {
        model::AskForm {
            outcome: outcome.to_string(),
            lang: None,
            counts: None,
            rows: vec![],
            value: None,
        }
    }

    fn counts_form(total: i64) -> model::AskForm {
        model::AskForm {
            outcome: "answered".to_string(),
            lang: None,
            counts: Some(model::AskFormCounts { total }),
            rows: vec![],
            value: None,
        }
    }

    fn rows_form(sender_displays: &[&str]) -> model::AskForm {
        model::AskForm {
            outcome: "answered".to_string(),
            lang: None,
            counts: None,
            rows: sender_displays
                .iter()
                .map(|name| model::AskFormRow {
                    sender_display: Some(name.to_string()),
                })
                .collect(),
            value: None,
        }
    }

    fn value_form(value: model::AskFormValue) -> model::AskForm {
        model::AskForm {
            outcome: "answered".to_string(),
            lang: None,
            counts: None,
            rows: vec![],
            value: Some(value),
        }
    }

    fn typed_date(day: &str) -> model::AskFormValue {
        model::AskFormValue {
            kind: Some("date".to_string()),
            date: Some(day.to_string()),
            number: None,
            text: None,
        }
    }

    fn typed_number(number: f64) -> model::AskFormValue {
        model::AskFormValue {
            kind: Some("number".to_string()),
            date: None,
            number: Some(number),
            text: None,
        }
    }

    fn typed_text(text: &str) -> model::AskFormValue {
        model::AskFormValue {
            kind: Some("text".to_string()),
            date: None,
            number: None,
            text: Some(text.to_string()),
        }
    }

    fn french_ask_with_lang(lang: Option<&str>) -> model::PredictedAsk {
        model::PredictedAsk {
            query_id: FRENCH_QUERY_ID.to_string(),
            answer: Some("Amélie Lavoie — Fondation Rivière".to_string()),
            answered: true,
            form: Some(model::AskForm {
                outcome: "answered".to_string(),
                lang: lang.map(str::to_string),
                counts: None,
                rows: vec![],
                value: None,
            }),
        }
    }

    fn query(
        id: &str,
        refusal: bool,
        expected_count: Option<i64>,
        answer_json: Option<serde_json::Value>,
    ) -> model::TruthQuery {
        let mut query = model::TruthQuery::from_answer(id.to_string(), refusal, answer_json);
        query.expected_count = expected_count;
        query
    }

    fn entity_truth() -> model::Truth {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![
            truth_entity("P", "Sarah Chen", &["s.chen"], false, &["e1"]),
            truth_entity("T", "Zorblax", &[], true, &[]),
        ];
        truth
    }

    #[test]
    fn extraction_one_correct_one_trap() {
        let truth = entity_truth();
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![
            mention(Some("e1@example.test"), "Sarah Chen"),
            mention(Some("e1@example.test"), "Zorblax"),
        ];
        let card = score(&preds, &truth);
        let line = card.extraction;
        assert_eq!(line.correct, 1);
        assert_eq!(line.missed, 0);
        assert_eq!(line.spurious, 1);
        assert_eq!(line.trap_spurious, 1);
        assert_eq!(line.n_gold, 1);
        // Pred set {(e1,P),(e1,T)} vs gold {(e1,P)}: precision 1/2,
        // recall 1.
        close(line.f1, 2.0 / 3.0);
        assert_eq!(card.trust.trap_inventions, 1);
    }

    #[test]
    fn extraction_aggregate_mentions_excluded() {
        let truth = entity_truth();
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![
            mention(Some("e1@example.test"), "Sarah Chen"),
            mention(Some("e1@example.test"), "Zorblax"),
            mention(None, "Sarah Chen"),
            mention(None, "Zorblax"),
        ];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.correct, 1);
        assert_eq!(line.missed, 0);
        assert_eq!(line.spurious, 1);
        assert_eq!(line.trap_spurious, 1);
        assert_eq!(line.n_gold, 1);
        close(line.f1, 2.0 / 3.0);
    }

    #[test]
    fn extraction_shared_alias_form_resolves_every_entity() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![
            truth_entity("P", "Bob Page", &["Bob"], false, &["e1"]),
            truth_entity("Q", "Bob Reyes", &["Bob"], false, &[]),
        ];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![mention(Some("e1@example.test"), "Bob")];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.n_gold, 1);
        assert_eq!(line.correct, 1);
        assert_eq!(line.missed, 0);
        assert_eq!(line.spurious, 0);
        assert_eq!(line.trap_spurious, 0);
        // The shared form seeds both (e1,P) and (e1,Q): precision 1/2.
        close(line.f1, 2.0 / 3.0);
    }

    /// A bare given name resolves: the key's region scan mints rows
    /// from "Hi Sarah,", so the scorer's vocabulary must carry the
    /// same first-name form the text — and the app's verbatim quotes —
    /// use.
    #[test]
    fn extraction_given_name_form_resolves() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![truth_entity("P", "Sarah Chen", &["Sadie"], false, &["e1"])];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![mention(Some("e1@example.test"), "Sarah")];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.n_gold, 1);
        assert_eq!(line.correct, 1);
        assert_eq!(line.spurious, 0);
        close(line.f1, 1.0);
    }

    /// Org names never resolve by bare first word: the key mints org
    /// rows only from full declared forms, so the scorer must not
    /// resolve a lone "Fieldnotes" either.
    #[test]
    fn extraction_org_first_word_does_not_resolve() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![model::TruthEntity {
            entity_type: "organization".to_string(),
            ..truth_entity(
                "O",
                "Fieldnotes Weekly",
                &["The Fieldnotes Weekly"],
                false,
                &["e1"],
            )
        }];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![mention(Some("e1@example.test"), "Fieldnotes")];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.n_gold, 1);
        assert_eq!(line.correct, 0);
        assert_eq!(line.spurious, 1);
        assert_eq!(line.n_predicted, 0);
        close(line.f1, 0.0);
    }

    /// Header rows are tagged but never scored: they mint no gold pairs,
    /// and predicting a header-only pair is spurious — a header row
    /// never rescues a mention.
    #[test]
    fn extraction_header_rows_stay_unscored() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![model::TruthEntity {
            mentioned_in: model::MentionSurfaces {
                header: email_set(&["e1"]),
                ..model::MentionSurfaces::default()
            },
            ..truth_entity("P", "Sarah Chen", &["s.chen"], false, &[])
        }];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![mention(Some("e1@example.test"), "Sarah Chen")];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.n_gold, 0, "header mints no gold pairs");
        assert_eq!(line.correct, 0);
        assert_eq!(line.missed, 0);
        assert_eq!(line.header_unscored, 1, "header rows still tallied");
        assert_eq!(line.spurious, 1, "a header-only pair is not gold");
        assert_eq!(line.trap_spurious, 0);
        close(line.f1, 0.0);
    }

    /// The per-surface numbers are a recall breakdown of gold by
    /// surface: caught means the pair was predicted, whatever surface
    /// the prediction reported.
    #[test]
    fn extraction_per_surface_recall_breakdown() {
        let mut truth = truth_fixture(
            vec![
                truth_email("e1", "personal", "t1"),
                truth_email("e2", "personal", "t2"),
                truth_email("e3", "personal", "t3"),
            ],
            vec![
                truth_thread("t1", "singleton", &["e1"]),
                truth_thread("t2", "singleton", &["e2"]),
                truth_thread("t3", "singleton", &["e3"]),
            ],
            vec![],
        );
        truth.entities = vec![model::TruthEntity {
            mentioned_in: model::MentionSurfaces {
                prose: email_set(&["e1"]),
                greeting: email_set(&["e2"]),
                sign_off: email_set(&["e3"]),
                ..model::MentionSurfaces::default()
            },
            ..truth_entity("P", "Sarah Chen", &["s.chen"], false, &[])
        }];
        let mut preds = predictions(
            vec![
                predicted("e1", 1, Some("personal")),
                predicted("e2", 2, Some("personal")),
                predicted("e3", 3, Some("personal")),
            ],
            None,
        );
        preds.mentions = vec![
            mention(Some("e1@example.test"), "Sarah Chen"),
            mention_on(
                Some("e3@example.test"),
                "Sarah Chen",
                model::PredictedSurface::SignOff,
            ),
        ];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.n_gold, 3);
        assert_eq!(line.correct, 2);
        assert_eq!(line.missed, 1);
        assert_eq!(line.prose.gold, 1);
        assert_eq!(line.prose.caught, 1);
        assert_eq!(line.greeting.gold, 1);
        assert_eq!(line.greeting.caught, 0, "the e2 pair was never predicted");
        assert_eq!(line.sign_off.gold, 1);
        assert_eq!(line.sign_off.caught, 1);
        assert_eq!(line.predicted_greeting, 1);
        assert_eq!(line.predicted_sign_off, 1);
        assert_eq!(
            line.predicted_prose, 0,
            "the pipeline emits no prose mentions"
        );
        assert_eq!(line.spurious, 0);
    }

    /// Pair matching is surface-agnostic: a prediction reported on a
    /// different in-text surface than the gold row still counts
    /// correct and catches that surface's gold.
    #[test]
    fn extraction_pair_matching_ignores_prediction_surface() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![model::TruthEntity {
            mentioned_in: model::MentionSurfaces {
                greeting: email_set(&["e1"]),
                ..model::MentionSurfaces::default()
            },
            ..truth_entity("P", "Sarah Chen", &["s.chen"], false, &[])
        }];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.mentions = vec![mention_on(
            Some("e1@example.test"),
            "Sarah Chen",
            model::PredictedSurface::SignOff,
        )];
        let line = score(&preds, &truth).extraction;
        assert_eq!(line.n_gold, 1);
        assert_eq!(
            line.correct, 1,
            "gold-on-greeting, predicted-as-sign-off: still correct"
        );
        assert_eq!(line.missed, 0);
        assert_eq!(line.greeting.gold, 1);
        assert_eq!(line.greeting.caught, 1);
        assert_eq!(line.spurious, 0);
        close(line.f1, 1.0);
    }

    #[test]
    fn resolution_dash_when_none() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![truth_entity("P", "Bob", &["Bob", "Bobby"], false, &["e1"])];
        let preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        let line = score(&preds, &truth).resolution;
        assert!(line.dash);
        assert_eq!(line.n, 0);
        close(line.canonical_accuracy, 0.0);
    }

    #[test]
    fn resolution_scored_known() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![truth_entity("P", "Bob", &["Bob", "Bobby"], false, &["e1"])];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.resolutions = Some(vec![resolution("Bob", "P"), resolution("Bobby", "P")]);
        let line = score(&preds, &truth).resolution;
        assert!(!line.dash);
        assert_eq!(line.n, 2);
        close(line.canonical_accuracy, 1.0);
        close(line.b3, 1.0);
        close(line.b3_no_singletons, 1.0);
        assert_eq!(line.false_merges, 0);
        assert_eq!(line.missed_merges, 0);

        preds.resolutions = Some(vec![resolution("Bob", "P"), resolution("Bobby", "X")]);
        let line = score(&preds, &truth).resolution;
        assert_eq!(line.n, 2);
        close(line.canonical_accuracy, 0.5);
        close(line.b3, 2.0 / 3.0);
        close(line.b3_no_singletons, 2.0 / 3.0);
        assert_eq!(line.false_merges, 0);
        assert_eq!(line.missed_merges, 1);
    }

    #[test]
    fn resolution_same_name_distinct_messages_kept_apart() {
        let mut truth = truth_fixture(
            vec![
                truth_email("e1", "personal", "t1"),
                truth_email("e2", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "singleton", &["e1"]),
                truth_thread("t2", "singleton", &["e2"]),
            ],
            vec![],
        );
        truth.entities = vec![
            truth_entity("P", "Bob Page", &["Bob"], false, &["e1"]),
            truth_entity("Q", "Bob Reyes", &["Bob"], false, &["e2"]),
        ];
        let mut preds = predictions(
            vec![
                predicted("e1", 1, Some("personal")),
                predicted("e2", 2, Some("personal")),
            ],
            None,
        );
        preds.resolutions = Some(vec![
            resolution_in(Some("e1@example.test"), "Bob", "P"),
            resolution_in(None, "Bob", "Q"),
        ]);
        let line = score(&preds, &truth).resolution;
        assert_eq!(line.n, 2);
        close(line.canonical_accuracy, 1.0);
        close(line.b3, 1.0);
        assert_eq!(line.false_merges, 0);
        assert_eq!(line.missed_merges, 0);
    }

    #[test]
    fn resolution_false_merge_counted() {
        let mut truth = truth_fixture(
            vec![
                truth_email("e1", "personal", "t1"),
                truth_email("e2", "personal", "t2"),
            ],
            vec![
                truth_thread("t1", "singleton", &["e1"]),
                truth_thread("t2", "singleton", &["e2"]),
            ],
            vec![],
        );
        truth.entities = vec![
            truth_entity("P", "Bob", &["Bob"], false, &["e1"]),
            truth_entity("Q", "Alice", &["Alice"], false, &["e2"]),
        ];
        let mut preds = predictions(
            vec![
                predicted("e1", 1, Some("personal")),
                predicted("e2", 2, Some("personal")),
            ],
            None,
        );
        preds.resolutions = Some(vec![resolution("Bob", "X"), resolution("Alice", "X")]);
        let card = score(&preds, &truth);
        assert_eq!(card.resolution.false_merges, 1);
        assert_eq!(card.trust.false_merges, 1);
        close(card.resolution.canonical_accuracy, 0.0);
    }

    #[test]
    fn ask_count_query() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query("q1", false, Some(5), None)];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask(
            "q1",
            Some("From alice: 5 messages (1 unread) in your indexed mail."),
            true,
        )];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);
        assert_eq!(line.recorded, 0);
        assert_eq!(line.no_path, 0);
        assert_eq!(line.no_match_literal, 0);

        preds.asks = vec![ask(
            "q1",
            Some("From alice: 7 messages (1 unread) in your indexed mail."),
            true,
        )];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 0);
        assert_eq!(line.recorded, 0);
        assert_eq!(line.no_path, 0);
    }

    /// A default run never asks drawer questions, so its record
    /// carries core asks only. The drawer query must grade as absent
    /// — outside every counter — instead of dragging the strict rate
    /// down as a never-answered miss.
    #[test]
    fn ask_drawer_without_ask_row_grades_as_absent() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut drawer = query("q42", true, None, None);
        drawer.drawer = true;
        truth.queries = vec![query("q1", false, Some(5), None), drawer];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask(
            "q1",
            Some("From alice: 5 messages (1 unread) in your indexed mail."),
            true,
        )];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1, "only the core query counts");
        assert_eq!(line.strict_correct, 1);
        assert_eq!(line.no_path, 0, "the unasked drawer is absent, not a miss");
        assert_eq!(line.recorded, 0);
    }

    /// A checkpoint run opted in: its record carries the drawer ask,
    /// and the drawer query grades like any other strict question.
    #[test]
    fn ask_drawer_with_ask_row_grades_normally() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut drawer = query("q42", false, Some(7), None);
        drawer.drawer = true;
        truth.queries = vec![query("q1", false, Some(5), None), drawer];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![
            ask(
                "q1",
                Some("From alice: 5 messages (1 unread) in your indexed mail."),
                true,
            ),
            ask("q42", Some("From b: 7 messages (last 7 days)"), true),
        ];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 2, "the opted-in drawer joins the set");
        assert_eq!(line.strict_correct, 2);
        assert_eq!(line.no_path, 0);
    }

    /// An opted-in record that carries the drawer ask but never got
    /// an answer still counts as a miss — inclusion restores the full
    /// grading contract.
    #[test]
    fn ask_drawer_ask_row_unanswered_is_a_miss() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut drawer = query("q42", true, None, None);
        drawer.drawer = true;
        truth.queries = vec![query("q1", false, Some(5), None), drawer];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![
            ask(
                "q1",
                Some("From alice: 5 messages (1 unread) in your indexed mail."),
                true,
            ),
            ask("q42", None, false),
        ];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 2);
        assert_eq!(line.strict_correct, 1);
        assert_eq!(line.no_path, 1);
    }

    #[test]
    fn ask_count_grades_first_digit_run_only() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask("q1", Some("From b: 3 messages (last 7 days)"), true)];
        truth.queries = vec![query("q1", false, Some(7), None)];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 0);

        truth.queries = vec![query("q1", false, Some(3), None)];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);
    }

    #[test]
    fn ask_refusal_query() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![truth_entity("P", "Bob", &["Bobby"], false, &["e1"])];
        truth.queries = vec![query(
            "q1",
            true,
            None,
            Some(serde_json::json!({"entity": "P"})),
        )];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask("q1", Some("I don't have any messages with Bob."), true)];
        let card = score(&preds, &truth);
        assert_eq!(card.ask.strict_total, 1);
        assert_eq!(card.ask.strict_correct, 1);
        assert_eq!(card.trust.missed_refusals, 0);

        preds.asks = vec![ask("q1", Some("I don't have any messages with Bob!"), true)];
        let card = score(&preds, &truth);
        assert_eq!(card.ask.strict_total, 1);
        assert_eq!(card.ask.strict_correct, 0);
        assert_eq!(card.trust.missed_refusals, 1);
    }

    #[test]
    fn ask_no_path_and_prose() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![
            query("q1", false, None, None),
            query("q2", false, None, None),
            query("q3", false, None, None),
        ];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![
            ask("q1", None, false),
            ask(
                "q2",
                Some("Bob raised the launch in Tuesday's thread."),
                true,
            ),
            ask("q3", Some("I don't have anything on that."), true),
        ];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.no_path, 1);
        assert_eq!(line.recorded, 2);
        assert_eq!(line.no_match_literal, 1);
        assert_eq!(line.strict_total, 0);
        assert_eq!(line.strict_correct, 0);
    }

    /// The per-question verdicts are the unit the aggregate counts:
    /// aggregating them by hand must reproduce score_ask exactly, and
    /// the cause codes name the grading path taken.
    #[test]
    fn ask_verdicts_reproduce_the_aggregate_and_carry_causes() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![
            query("q_count", false, Some(5), None),
            query(
                "q_trap",
                true,
                None,
                Some(serde_json::json!({"entity": "P"})),
            ),
            query("q_prose", false, None, None),
        ];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![
            ask("q_count", Some("7 messages"), true),
            ask("q_trap", None, false),
            ask("q_prose", Some("some prose answer"), true),
        ];
        let (verdicts, missed_refusals) = ask_verdicts(&preds, &truth);
        assert_eq!(verdicts.len(), 3);
        let by_id = |id: &str| verdicts.iter().find(|v| v.query_id == id).unwrap();
        let count = by_id("q_count");
        assert!(count.strict && count.graded == Some(false) && !count.no_path);
        assert_eq!(count.cause, "count-string");
        let trap = by_id("q_trap");
        assert!(trap.strict && trap.no_path && trap.graded.is_none());
        assert_eq!(trap.cause, "never-answered");
        let recorded = by_id("q_prose");
        assert!(!recorded.strict && recorded.graded.is_none() && !recorded.no_path);
        assert_eq!(recorded.cause, "recorded");
        assert_eq!(
            missed_refusals, 0,
            "never-answered is no-path, not a missed refusal"
        );

        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 2);
        assert_eq!(line.strict_correct, 0);
        assert_eq!(line.no_path, 1);
        assert_eq!(line.recorded, 1);
    }

    #[test]
    fn ask_form_counts_grade_total_exactly() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query("q1", false, Some(5), None)];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask_form("q1", counts_form(5))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);
        assert_eq!(line.recorded, 0);

        // Wrong total and missing counts both fail; the rendered text
        // ("7 messages (last 5 days)") no longer influences grading.
        preds.asks = vec![ask_form("q1", counts_form(7))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);

        preds.asks = vec![ask_form("q1", form("answered"))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);
    }

    #[test]
    fn ask_form_refusal_via_outcome() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![truth_entity("P", "Bob", &["Bobby"], false, &["e1"])];
        truth.queries = vec![query(
            "q1",
            true,
            None,
            Some(serde_json::json!({"entity": "P"})),
        )];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask_form("q1", form("no_match"))];
        let card = score(&preds, &truth);
        assert_eq!(card.ask.strict_total, 1);
        assert_eq!(card.ask.strict_correct, 1);
        assert_eq!(card.ask.no_match_literal, 1);
        assert_eq!(card.trust.missed_refusals, 0);

        // Answering instead of refusing fails and counts as missed —
        // whatever sentence the renderer produced.
        preds.asks = vec![ask_form("q1", form("answered"))];
        let card = score(&preds, &truth);
        assert_eq!(card.ask.strict_total, 1);
        assert_eq!(card.ask.strict_correct, 0);
        assert_eq!(card.trust.missed_refusals, 1);
    }

    #[test]
    fn ask_form_no_match_via_outcome() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query("q1", false, None, None)];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        // Outcome decides, even when the rendered text drifted off the
        // pinned sentence.
        preds.asks = vec![ask_form("q1", form("no_match"))];
        let mut answered = ask_form("q1", form("answered"));
        answered.answer = Some("pas de message correspondant".to_string());
        let line = score(&preds, &truth).ask;
        assert_eq!(line.no_match_literal, 1);
        // Cross-cutting count like the string path: an answered
        // no_match on an ungradeable query is still recorded.
        assert_eq!(line.recorded, 1);

        preds.asks = vec![answered];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.no_match_literal, 0);
        assert_eq!(line.recorded, 1);
    }

    #[test]
    fn ask_form_name_rows_set_grading() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query(
            "q1",
            false,
            None,
            Some(serde_json::json!({"name": "Sarah Chen"})),
        )];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);

        // Duplicates and casing collapse: the row set equals {sarah chen}.
        preds.asks = vec![ask_form("q1", rows_form(&["Sarah Chen", "SARAH  chen"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);
        assert_eq!(line.recorded, 0);

        // An extra sender breaks the set; no rows at all breaks it too.
        preds.asks = vec![ask_form("q1", rows_form(&["Sarah Chen", "Bob Reyes"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);

        preds.asks = vec![ask_form("q1", form("answered"))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);

        // A no_match outcome on a name-expected query is strict-wrong
        // (the mail exists), not recorded.
        preds.asks = vec![ask_form("q1", form("no_match"))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 0);
        assert_eq!(line.no_match_literal, 1);
        assert_eq!(line.recorded, 0);

        // Formless (old record): the name shape is ungradeable and
        // falls to the recorded tier — not strict.
        preds.asks = vec![ask("q1", Some("Sarah Chen, mostly."), true)];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 0);
        assert_eq!(line.recorded, 1);
    }

    /// Value and entity-list shapes now grade through the typed form;
    /// the shapes that stay recorded are email yields and lists whose
    /// gold carries non-entity items (expected_list None).
    #[test]
    fn ask_uncovered_shapes_stay_recorded_with_forms() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut q_list = query(
            "q_list",
            false,
            None,
            Some(serde_json::json!({"list": [{"entity": "P01"}]})),
        );
        q_list.expected_list = Some(vec!["Bob Reyes".to_string()]);
        let mut q_records = query(
            "q_records",
            false,
            None,
            Some(serde_json::json!({"list": [{"date": "d", "value": "v"}]})),
        );
        q_records.expected_list = None;
        truth.queries = vec![
            query(
                "q_email",
                false,
                None,
                Some(serde_json::json!({"email": "E034"})),
            ),
            q_list,
            q_records,
        ];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![
            ask_form("q_email", rows_form(&["Bob Reyes"])),
            ask_form("q_list", rows_form(&["P01"])),
            ask_form("q_records", rows_form(&["Bob Reyes"])),
        ];
        let line = score(&preds, &truth).ask;
        assert_eq!(
            line.strict_total, 1,
            "only the entity-list shape joins the strict tier; email and record lists never do"
        );
        // The list row set mismatches its gold display name: graded
        // wrong, never recorded.
        assert_eq!(line.strict_correct, 0);
        assert_eq!(line.recorded, 2);
        assert_eq!(line.no_path, 0);
        // The recorded section carries each ungraded one with its
        // expected key and the repeat's actual text.
        let by_id = |id: &str| {
            line.recorded_items
                .iter()
                .find(|item| item.query_id == id)
                .unwrap_or_else(|| panic!("missing recorded item {id}"))
        };
        assert_eq!(by_id("q_email").expected, "E034");
        assert_eq!(
            by_id("q_records").expected,
            "1 items: {\"date\":\"d\",\"value\":\"v\"}"
        );
        assert!(by_id("q_email").actual.is_some());

        // With the gold display in the rows the list grades correct.
        preds.asks = vec![
            ask_form("q_email", rows_form(&["Bob Reyes"])),
            ask_form("q_list", rows_form(&["BOB  reyes"])),
            ask_form("q_records", rows_form(&["Bob Reyes"])),
        ];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 1);
        assert_eq!(line.recorded, 2);
    }

    /// Tier routing per shape class: the strict tier is refusal,
    /// count, and any name/org projection carried on a typed form;
    /// everything else is recorded.
    #[test]
    fn ask_tier_derivation_routes_every_shape_class() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.entities = vec![truth_entity("P", "Bob", &["Bob"], false, &["e1"])];
        truth.queries = vec![
            query(
                "q_refusal",
                true,
                None,
                Some(serde_json::json!({"entity": "P"})),
            ),
            query(
                "q_missing",
                true,
                None,
                Some(serde_json::json!({"missing": true})),
            ),
            query(
                "q_count",
                false,
                Some(3),
                Some(serde_json::json!({"count": 3})),
            ),
            query(
                "q_name",
                false,
                None,
                Some(serde_json::json!({"name": "Bob"})),
            ),
            query(
                "q_org",
                false,
                None,
                Some(serde_json::json!({"organization": "Meridian Bank"})),
            ),
            query(
                "q_pair",
                false,
                None,
                Some(serde_json::json!({"name": "Bob", "organization": "Meridian Bank"})),
            ),
            query(
                "q_value",
                false,
                None,
                Some(serde_json::json!({"value": "490"})),
            ),
            query(
                "q_mixed",
                false,
                None,
                Some(serde_json::json!({"name": "Bob", "topic": "loft"})),
            ),
        ];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = truth
            .queries
            .iter()
            .map(|query| ask_form(&query.query_id, form("answered")))
            .collect();
        let (verdicts, _) = ask_verdicts(&preds, &truth);
        let by_id = |id: &str| verdicts.iter().find(|v| v.query_id == id).unwrap();
        assert_eq!(by_id("q_refusal").cause, "refusal-form");
        assert_eq!(by_id("q_missing").cause, "refusal-form");
        assert_eq!(by_id("q_count").cause, "count-form");
        assert_eq!(by_id("q_name").cause, "name-form");
        assert_eq!(by_id("q_org").cause, "org-form");
        assert_eq!(by_id("q_pair").cause, "pair-form");
        for id in [
            "q_refusal",
            "q_missing",
            "q_count",
            "q_name",
            "q_org",
            "q_pair",
            "q_value",
        ] {
            assert!(by_id(id).strict, "{id} must land in the strict tier");
        }
        // The value gold now grades: an answered form with no value
        // slot is a wrong answer, and the cause names it.
        assert_eq!(by_id("q_value").cause, "value_mismatch");
        assert!(
            !by_id("q_mixed").strict,
            "q_mixed must land in the recorded tier"
        );
        assert_eq!(by_id("q_mixed").cause, "recorded");
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 7);
        assert_eq!(line.recorded, 1);
    }

    /// Organization equality reuses the sole-name conventions: the
    /// rows' display set must equal the expected org, normalized.
    #[test]
    fn ask_org_projection_grades_by_display_set() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query(
            "q1",
            false,
            None,
            Some(serde_json::json!({"organization": "Meridian Bank"})),
        )];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);

        // Casing and whitespace collapse exactly like name grading.
        preds.asks = vec![ask_form("q1", rows_form(&["MERIDIAN  bank"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);

        // A different display is a strict miss.
        preds.asks = vec![ask_form("q1", rows_form(&["Northlight Studio"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);

        // Formless records fall to the recorded tier, never grade.
        preds.asks = vec![ask("q1", Some("Meridian Bank, presumably."), true)];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 0);
        assert_eq!(line.recorded, 1);
    }

    /// A joint name+organization pair grades strict only when the
    /// rows' display set carries BOTH displays: one-of-two is a fail.
    #[test]
    fn ask_pair_projection_needs_both_fields() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query(
            "q1",
            false,
            None,
            Some(serde_json::json!({"name": "Camille Duret", "organization": "Northlight Studio"})),
        )];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);

        // Match: both displays, order and casing irrelevant.
        preds.asks = vec![ask_form(
            "q1",
            rows_form(&["northlight studio", "CAMILLE  duret"]),
        )];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);

        // Half-match: the name without its org is a fail — org
        // confusion must never pass.
        preds.asks = vec![ask_form("q1", rows_form(&["Camille Duret"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 0);

        // Half-match on the other side fails too.
        preds.asks = vec![ask_form("q1", rows_form(&["Northlight Studio"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);

        // Mismatch: right name, wrong org.
        preds.asks = vec![ask_form(
            "q1",
            rows_form(&["Camille Duret", "Meridian Bank"]),
        )];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);

        // An extra display breaks the set like every projection shape.
        preds.asks = vec![ask_form(
            "q1",
            rows_form(&["Camille Duret", "Northlight Studio", "Bob Reyes"]),
        )];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_correct, 0);
    }

    /// Typed-value gold grades all-or-nothing through the form's value
    /// slot: same calendar day for dates, exact f64 for numbers, the
    /// trimmed verbatim quote for texts. Wrong kind, missing value, and
    /// near-miss payloads are all strict misses with distinct causes.
    #[test]
    fn ask_value_gold_grades_exact_payloads() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![
            query(
                "q_date",
                false,
                None,
                Some(serde_json::json!({"value": "2026-11-15"})),
            ),
            query(
                "q_number",
                false,
                None,
                Some(serde_json::json!({"value": "1450"})),
            ),
            query(
                "q_text",
                false,
                None,
                Some(serde_json::json!({"value": "the launch moved to Friday"})),
            ),
        ];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        let line_for = |preds: &model::Predictions| score(preds, &truth).ask;

        // Exact payloads: correct, value-form cause.
        preds.asks = vec![
            ask_form("q_date", value_form(typed_date("2026-11-15"))),
            ask_form("q_number", value_form(typed_number(1450.0))),
            ask_form(
                "q_text",
                value_form(typed_text("  the launch moved to Friday  ")),
            ),
        ];
        let line = line_for(&preds);
        assert_eq!(line.strict_total, 3);
        assert_eq!(line.strict_correct, 3);

        // A date one day off is a strict miss (value_mismatch).
        preds.asks = vec![ask_form("q_date", value_form(typed_date("2026-11-16")))];
        let line = line_for(&preds);
        assert_eq!(line.strict_correct, 0);
        let (verdicts, _) = ask_verdicts(&preds, &truth);
        assert_eq!(verdicts[0].cause, "value_mismatch");

        // A wrong number is a strict miss.
        preds.asks = vec![ask_form("q_number", value_form(typed_number(1449.0)))];
        assert_eq!(line_for(&preds).strict_correct, 0);

        // Text one character off is a strict miss — no fuzzy match.
        preds.asks = vec![ask_form(
            "q_text",
            value_form(typed_text("the launch moved to Fryday")),
        )];
        assert_eq!(line_for(&preds).strict_correct, 0);

        // A crossed kind (gold date, form number) fails with the
        // kind-mismatch cause.
        preds.asks = vec![ask_form("q_date", value_form(typed_number(20261115.0)))];
        let line = line_for(&preds);
        assert_eq!(line.strict_correct, 0);
        let (verdicts, _) = ask_verdicts(&preds, &truth);
        assert_eq!(verdicts[0].cause, "value_kind_mismatch");

        // No value slot at all is a plain mismatch.
        preds.asks = vec![ask_form("q_date", form("answered"))];
        let line = line_for(&preds);
        assert_eq!(line.strict_correct, 0);
        let (verdicts, _) = ask_verdicts(&preds, &truth);
        assert_eq!(verdicts[0].cause, "value_mismatch");

        // Formless records (older runs) stay recorded, never grade.
        preds.asks = vec![ask("q_date", Some("November 15th, probably."), true)];
        let line = line_for(&preds);
        assert_eq!(line.strict_total, 0);
        assert_eq!(line.recorded, 1);
    }

    /// Entity-list gold grades as an exact normalized set: order and
    /// duplicates collapse, one missing or one invented member is a
    /// strict miss whose cause is list_mismatch, with the set
    /// difference reported as diagnostics.
    #[test]
    fn ask_list_gold_grades_exact_sets() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut q_list = query(
            "q_list",
            false,
            None,
            Some(serde_json::json!({"list": [
                {"entity": "P01"}, {"entity": "P02"}, {"entity": "P03"}
            ]})),
        );
        q_list.expected_list = Some(vec![
            "Sarah Chen".to_string(),
            "Bob Reyes".to_string(),
            "Devi Rao".to_string(),
        ]);
        truth.queries = vec![q_list];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        let line_for = |preds: &model::Predictions| score(preds, &truth).ask;

        // Order shuffled, one name duplicated: still an exact set.
        preds.asks = vec![ask_form(
            "q_list",
            rows_form(&["Devi Rao", "BOB  reyes", "Sarah Chen", "bob reyes"]),
        )];
        let line = line_for(&preds);
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);
        assert!(line.list_diagnostics.is_empty());

        // One gold name missing plus one stranger invented: strict
        // miss, list_mismatch, diagnostics name both sides.
        preds.asks = vec![ask_form(
            "q_list",
            rows_form(&["Sarah Chen", "Bob Reyes", "Stranger Person"]),
        )];
        let line = line_for(&preds);
        assert_eq!(line.strict_correct, 0);
        let (verdicts, _) = ask_verdicts(&preds, &truth);
        assert_eq!(verdicts[0].cause, LIST_MISMATCH);
        let [detail] = line.list_diagnostics.as_slice() else {
            panic!("exactly one failing list");
        };
        assert_eq!(detail.got, 3);
        assert_eq!(detail.expected, 3);
        assert_eq!(detail.missed, ["devi rao"]);
        assert_eq!(detail.invented, ["stranger person"]);

        // Half the set is still all-or-nothing wrong.
        preds.asks = vec![ask_form("q_list", rows_form(&["Sarah Chen"]))];
        assert_eq!(line_for(&preds).strict_correct, 0);

        // Formless records stay recorded.
        preds.asks = vec![ask("q_list", Some("Sarah Chen and friends."), true)];
        let line = line_for(&preds);
        assert_eq!(line.strict_total, 0);
        assert_eq!(line.recorded, 1);
    }

    /// A gold list whose display names dedupe below the item count
    /// (two entities sharing one canonical name) grades on the
    /// deduplicated set: one row naming the shared display is an exact
    /// match, never a missing-member miss.
    #[test]
    fn ask_list_gold_with_duplicate_display_names_grades_the_dedup_set() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        let mut q_list = query(
            "q_list",
            false,
            None,
            Some(serde_json::json!({"list": [{"entity": "P01"}, {"entity": "P02"}]})),
        );
        q_list.expected_list = Some(vec!["Bob Reyes".to_string(), "Bob Reyes".to_string()]);
        truth.queries = vec![q_list];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        preds.asks = vec![ask_form("q_list", rows_form(&["Bob Reyes"]))];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 1);
        assert_eq!(line.strict_correct, 1);
        assert!(line.list_diagnostics.is_empty());
    }

    /// Recorded-tier visibility: a recorded question's expected and
    /// actual both reach the card's recorded items while the strict
    /// counters never move.
    #[test]
    fn ask_recorded_items_carry_expected_and_actual_without_scoring() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query(
            "q1",
            false,
            None,
            Some(serde_json::json!({"email": "E034"})),
        )];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        let mut answered = ask_form("q1", form("answered"));
        answered.answer = Some("The contract thread\nE034 has it.".to_string());
        preds.asks = vec![answered];

        let line = score(&preds, &truth).ask;
        assert_eq!(line.strict_total, 0, "recorded never joins the headline");
        assert_eq!(line.strict_correct, 0);
        assert_eq!(line.recorded, 1);
        let [item] = line.recorded_items.as_slice() else {
            panic!("exactly one recorded item");
        };
        assert_eq!(item.query_id, "q1");
        assert_eq!(item.expected, "E034");
        assert_eq!(
            item.actual.as_deref(),
            Some("The contract thread E034 has it.")
        );

        // A never-answered recorded question still shows its expected
        // side, with the actual dash.
        preds.asks = vec![ask("q1", None, false)];
        let line = score(&preds, &truth).ask;
        assert_eq!(line.no_path, 1);
        let [item] = line.recorded_items.as_slice() else {
            panic!("exactly one recorded item");
        };
        assert_eq!(item.expected, "E034");
        assert_eq!(item.actual, None);
    }

    #[test]
    fn ask_form_degenerate_outcomes_are_no_path() {
        let mut truth = truth_fixture(
            vec![truth_email("e1", "personal", "t1")],
            vec![truth_thread("t1", "singleton", &["e1"])],
            vec![],
        );
        truth.queries = vec![query("q1", false, Some(5), None)];
        let mut preds = predictions(vec![predicted("e1", 1, Some("personal"))], None);
        for outcome in ["no_tool", "undecided", "unavailable"] {
            preds.asks = vec![ask_form("q1", form(outcome))];
            let line = score(&preds, &truth).ask;
            assert_eq!(line.no_path, 1, "outcome {outcome}");
            assert_eq!(line.strict_total, 1, "still a strict-eligible query");
            assert_eq!(line.strict_correct, 0);
            assert_eq!(line.recorded, 0);
        }
    }

    #[test]
    fn french_lang_pin_passes_on_fr_and_an_absent_field() {
        assert_eq!(
            french_lang_pin_failure(&[french_ask_with_lang(Some("fr"))]),
            None,
            "the pinned French tag passes"
        );
        assert_eq!(
            french_lang_pin_failure(&[french_ask_with_lang(None)]),
            None,
            "a form without the lang field cannot be checked, so it passes"
        );
    }

    #[test]
    fn french_lang_pin_fails_a_present_but_wrong_tag() {
        assert_eq!(
            french_lang_pin_failure(&[french_ask_with_lang(Some("en"))]),
            Some("en".to_string()),
            "an English tag on the French query names the observed value"
        );
    }

    #[test]
    fn french_lang_pin_skips_what_it_cannot_check() {
        // No French-query ask at all: the ask dimension's own buckets
        // grade the missing query; the pin has nothing to check.
        let plain = ask("Q01", Some("answered in prose"), true);
        assert_eq!(french_lang_pin_failure(&[plain]), None);
        // A formless French-query ask (pre-form record): no field to
        // check, the pin passes.
        let formless = model::PredictedAsk {
            query_id: FRENCH_QUERY_ID.to_string(),
            answer: Some("Amélie Lavoie".to_string()),
            answered: true,
            form: None,
        };
        assert_eq!(french_lang_pin_failure(&[formless]), None);
    }

    /// FRENCH_QUERY_ID is positional: if a corpus shift ever moves the
    /// French question off Q09, the pin silently grades nothing. Read
    /// the frozen manifest and check the French question really sits
    /// at the pinned id.
    #[test]
    fn french_query_id_matches_the_frozen_corpus() {
        let manifest = crate::expected::read(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scenarios/northlight-machine/manifest_eval.db"),
        )
        .unwrap();
        let french: Vec<&_> = manifest
            .queries
            .iter()
            .filter(|query| query.question.starts_with("Qui est "))
            .collect();
        assert_eq!(french.len(), 1, "exactly one French question");
        assert_eq!(
            french[0].id, FRENCH_QUERY_ID,
            "the frozen corpus moved its French query — update FRENCH_QUERY_ID \
             or the pin goes inert"
        );
    }

    /// The frozen corpus's tier split over the real answer shapes and
    /// the loader's list join: refusal/count/projection/value/list-of-
    /// entities land strict, everything else recorded. The core split
    /// pins the headline baseline; the drawer's rows are named
    /// separately so a corpus edit that moves either tier does so
    /// knowingly. Loads through `load_truth` — the entity-list join
    /// (and the record-list demotion) lives there, not in from_answer.
    #[test]
    fn frozen_corpus_tier_split_stays_29_strict_6_recorded() {
        let truth = crate::score::truth::load_truth(
            &(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scenarios/northlight-machine/manifest_eval.db")),
        )
        .unwrap();
        let mut strict = Vec::new();
        let mut recorded = Vec::new();
        let mut drawer_strict = Vec::new();
        let mut drawer_recorded = Vec::new();
        for query in &truth.queries {
            let strict_tier = query.refusal
                || query.expected_count.is_some()
                || query.is_projection()
                || query.expected_value.is_some()
                || query.expected_list.is_some();
            if strict_tier {
                strict.push(query.query_id.clone());
            } else {
                recorded.push(query.query_id.clone());
            }
            if query.drawer {
                if strict_tier {
                    drawer_strict.push(query.query_id.clone());
                } else {
                    drawer_recorded.push(query.query_id.clone());
                }
            }
        }
        assert_eq!(
            strict
                .iter()
                .filter(|id| !drawer_strict.contains(id))
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "Q01", "Q02", "Q03", "Q04", "Q06", "Q07", "Q08", "Q09", "Q10", "Q14", "Q15", "Q16",
                "Q17", "Q18", "Q20", "Q21", "Q23", "Q24", "Q25", "Q26", "Q27", "Q28", "Q29", "Q30",
                "Q31", "Q32", "Q33", "Q34", "Q35"
            ],
            "the core strict tier moved — the headline baseline moves with it"
        );
        assert_eq!(
            recorded
                .iter()
                .filter(|id| !drawer_recorded.contains(id))
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["Q05", "Q11", "Q12", "Q13", "Q19", "Q22"],
            "the core recorded tier moved"
        );
        assert_eq!(
            drawer_strict,
            ["Q36", "Q38", "Q40", "Q41", "Q42"],
            "the drawer's strict tier moved"
        );
        assert_eq!(
            drawer_recorded,
            ["Q37", "Q39"],
            "the drawer's recorded tier moved"
        );
        // The loader joined the entity lists to display names; the
        // record-valued lists were left recorded with the loud note.
        let q31 = truth
            .queries
            .iter()
            .find(|query| query.query_id == "Q31")
            .unwrap();
        assert_eq!(
            q31.expected_list,
            Some(vec!["Fondation Rivière".to_string()])
        );
        for query_id in ["Q13", "Q19", "Q22", "Q39"] {
            let query = truth
                .queries
                .iter()
                .find(|query| query.query_id == query_id)
                .unwrap();
            assert!(
                query.expected_list.is_none(),
                "{query_id} must stay ungradeable"
            );
        }
    }

    /// The oracle over the frozen corpus: every strict question must be
    /// gradeable and grade correct through its typed form (refusal
    /// outcomes, count totals, projection display rows, typed values,
    /// and entity-list display sets alike), and the recorded tier must
    /// carry every remaining question with a rendered expected side.
    #[test]
    fn frozen_corpus_oracle_grades_every_strict_form() {
        let truth = crate::score::truth::load_truth(
            &(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scenarios/northlight-machine/manifest_eval.db")),
        )
        .unwrap();
        let predictions = crate::score::oracle::truth_as_predictions(&truth);
        let (verdicts, missed_refusals) = ask_verdicts(&predictions, &truth);
        assert_eq!(verdicts.len(), 42);
        assert_eq!(missed_refusals, 0);

        let card = score(&predictions, &truth).ask;
        assert_eq!(card.strict_total, 34);
        assert_eq!(
            card.strict_correct, card.strict_total,
            "the oracle answers every strict form correctly"
        );
        assert_eq!(card.no_path, 0);
        assert_eq!(card.recorded, 8);
        assert_eq!(
            card.recorded_items.len(),
            8,
            "every recorded question appears in the section"
        );
        assert!(
            card.recorded_items
                .iter()
                .all(|item| !item.expected.is_empty()),
            "each recorded item renders an expected side"
        );
        assert!(
            card.list_diagnostics.is_empty(),
            "the oracle's list answers are exact: no diagnostics"
        );
    }

    /// The graded value questions, end to end on the frozen corpus:
    /// every value gold names its kind via the canonical string, the
    /// oracle synthesizes the matching payload, and a one-day date
    /// slip, an exact-number miss, or a one-character text slip is a
    /// strict zero.
    #[test]
    fn frozen_corpus_value_questions_grade_all_or_nothing() {
        let truth = crate::score::truth::load_truth(
            &(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scenarios/northlight-machine/manifest_eval.db")),
        )
        .unwrap();
        let value_ids = [
            "Q04", "Q08", "Q17", "Q18", "Q20", "Q21", "Q23", "Q24", "Q35",
        ];
        let kinds: Vec<&str> = value_ids
            .iter()
            .map(|id| {
                let query = truth
                    .queries
                    .iter()
                    .find(|query| query.query_id == *id)
                    .unwrap();
                match query.expected_value.as_ref().unwrap() {
                    model::TypedGold::Date(_) => "date",
                    model::TypedGold::Number(_) => "number",
                    model::TypedGold::Text(_) => "text",
                }
            })
            .collect();
        assert_eq!(
            kinds,
            ["date", "date", "text", "text", "number", "number", "text", "text", "text"]
        );

        let mut predictions = crate::score::oracle::truth_as_predictions(&truth);
        let off_by_one_day = model::AskFormValue {
            kind: Some("date".to_string()),
            date: Some("2024-01-07".to_string()),
            number: None,
            text: None,
        };
        let ask = predictions
            .asks
            .iter_mut()
            .find(|ask| ask.query_id == "Q04")
            .unwrap();
        if let Some(form) = ask.form.as_mut() {
            form.value = Some(off_by_one_day);
        }
        let card = score(&predictions, &truth).ask;
        assert_eq!(
            card.strict_correct,
            card.strict_total - 1,
            "a one-day-off date is a strict miss"
        );

        // An exact-value form restores the perfect run.
        let predictions = crate::score::oracle::truth_as_predictions(&truth);
        let card = score(&predictions, &truth).ask;
        assert_eq!(card.strict_correct, card.strict_total);
    }

    /// The graded entity-list questions on the frozen corpus: a 9-of-10
    /// answer with one invented name is a strict zero, with the set
    /// difference reported as diagnostics.
    #[test]
    fn frozen_corpus_list_questions_grade_all_or_nothing() {
        let truth = crate::score::truth::load_truth(
            &(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scenarios/northlight-machine/manifest_eval.db")),
        )
        .unwrap();
        let mut predictions = crate::score::oracle::truth_as_predictions(&truth);
        let q30 = truth
            .queries
            .iter()
            .find(|query| query.query_id == "Q30")
            .unwrap();
        let gold = q30.expected_list.as_ref().unwrap();
        assert_eq!(gold.len(), 7);
        // 6 of 7 gold names kept, one dropped, one stranger invented.
        let mut rows: Vec<String> = gold[..6].to_vec();
        rows.push("Stranger Person".to_string());
        let ask = predictions
            .asks
            .iter_mut()
            .find(|ask| ask.query_id == "Q30")
            .unwrap();
        if let Some(form) = ask.form.as_mut() {
            form.rows = rows
                .into_iter()
                .map(|name| model::AskFormRow {
                    sender_display: Some(name),
                })
                .collect();
        }
        let card = score(&predictions, &truth).ask;
        assert_eq!(
            card.strict_correct,
            card.strict_total - 1,
            "6-of-7 plus one invention is a strict miss"
        );
        let [detail] = card.list_diagnostics.as_slice() else {
            panic!("exactly one failing list question");
        };
        assert_eq!(detail.query_id, "Q30");
        assert_eq!(detail.got, 7);
        assert_eq!(detail.missed.len(), 1);
        assert_eq!(detail.invented, ["stranger person"]);
    }

    // --- fact agreement ----------------------------------------------------

    fn fact(
        id: &str,
        kind: &str,
        value_date: Option<&str>,
        value_number: Option<&str>,
        value: &str,
        evidence: &[&str],
    ) -> model::PredictedFact {
        model::PredictedFact {
            message: format!("{id}@{DOMAIN}"),
            kind: kind.to_string(),
            value: value.to_string(),
            value_date: value_date.map(str::to_string),
            value_number: value_number.map(str::to_string),
            evidence: evidence.iter().map(|span| span.to_string()).collect(),
        }
    }

    fn gold_row(
        email_id: &str,
        key: &str,
        kind: Option<&str>,
        gold: model::TypedGold,
    ) -> model::TruthFactGold {
        model::TruthFactGold {
            email_id: email_id.to_string(),
            thread_id: "t1".to_string(),
            position: 1,
            key: key.to_string(),
            kind: kind.map(str::to_string),
            gold,
        }
    }

    fn facts_truth(rows: Vec<model::TruthFactGold>, bodies: &[(&str, &str)]) -> model::Truth {
        let mut truth = truth_fixture(
            vec![
                truth_email("e1", "personal", "t1"),
                truth_email("e2", "personal", "t1"),
            ],
            vec![truth_thread("t1", "chain", &["e1", "e2"])],
            vec![],
        );
        truth.fact_gold = model::FactGold {
            rows,
            bodies: bodies
                .iter()
                .map(|(id, body)| (id.to_string(), body.to_string()))
                .collect(),
        };
        truth
    }

    #[test]
    fn facts_perfect_set_scores_all_three_lines() {
        let truth = facts_truth(
            vec![
                gold_row(
                    "e1",
                    "deadline",
                    Some("deadline"),
                    model::TypedGold::Date("2026-02-03".to_string()),
                ),
                gold_row(
                    "e1",
                    "balance",
                    Some("amount"),
                    model::TypedGold::Number(490.0),
                ),
                gold_row(
                    "e2",
                    "promise",
                    Some("promise"),
                    model::TypedGold::Text("the draft lands by Friday".to_string()),
                ),
                gold_row(
                    "e2",
                    "status",
                    Some("status"),
                    model::TypedGold::Text("signage installed".to_string()),
                ),
            ],
            &[
                (
                    "e1",
                    "The balance is 490 and the first draft is due 3 February 2026.",
                ),
                (
                    "e2",
                    "The signage installed update came with: the draft lands by Friday.",
                ),
            ],
        );
        let predictions = model::Predictions {
            facts: vec![
                fact(
                    "e1",
                    "deadline",
                    Some("2026-02-03"),
                    None,
                    "3 February 2026",
                    &["due 3 February 2026"],
                ),
                fact(
                    "e1",
                    "amount",
                    None,
                    Some("490"),
                    "490",
                    &["balance is 490"],
                ),
                fact(
                    "e2",
                    "promise",
                    None,
                    None,
                    "the draft lands by Friday",
                    &["the draft lands by Friday"],
                ),
                fact(
                    "e2",
                    "status",
                    None,
                    None,
                    "signage installed",
                    &["signage installed"],
                ),
            ],
            ..model::Predictions::default()
        };
        let line = score(&predictions, &truth).facts;
        assert!(!line.dash);
        for (name, kind) in [
            ("deadline", &line.deadline),
            ("amount", &line.amount),
            ("promise", &line.promise),
            ("status", &line.status),
        ] {
            assert_eq!(
                (
                    kind.gold,
                    kind.recall_hits,
                    kind.exact_value,
                    kind.evidence_ok
                ),
                (1, 1, 1, 1),
                "{name}"
            );
            assert_eq!(
                kind.recall_miss + kind.structure + kind.value_miss + kind.evidence_miss,
                0,
                "{name}"
            );
        }
        assert_eq!(line.extraneous, 0);
        assert!(facts_perfect(&line));
    }

    #[test]
    fn facts_dash_without_gold() {
        let truth = facts_truth(vec![], &[("e1", "body")]);
        let predictions = model::Predictions::default();
        let card = score(&predictions, &truth);
        assert!(card.facts.dash);
    }

    #[test]
    fn facts_wrong_value_deadline_lands_in_value_bucket() {
        let truth = facts_truth(
            vec![gold_row(
                "e1",
                "deadline",
                Some("deadline"),
                model::TypedGold::Date("2026-02-03".to_string()),
            )],
            &[("e1", "due 3 February 2026")],
        );
        let day_off = model::Predictions {
            facts: vec![fact(
                "e1",
                "deadline",
                Some("2026-02-04"),
                None,
                "4 February 2026",
                &["due 4 February 2026"],
            )],
            ..model::Predictions::default()
        };
        let line = score(&day_off, &truth).facts.deadline;
        assert_eq!((line.gold, line.recall_hits, line.exact_value), (1, 1, 0));
        assert_eq!(
            (
                line.recall_miss,
                line.structure,
                line.value_miss,
                line.evidence_miss
            ),
            (0, 0, 1, 0)
        );

        let crossed = model::Predictions {
            facts: vec![fact("e1", "deadline", None, Some("3"), "3", &["3"])],
            ..model::Predictions::default()
        };
        let line = score(&crossed, &truth).facts.deadline;
        assert_eq!(
            (line.recall_hits, line.structure, line.value_miss),
            (1, 1, 0),
            "a deadline fact with no date payload is present-wrong-type"
        );
    }

    #[test]
    fn facts_missing_promise_is_a_recall_miss_and_absent_email_too() {
        let truth = facts_truth(
            vec![
                gold_row(
                    "e2",
                    "promise",
                    Some("promise"),
                    model::TypedGold::Text("the draft lands by Friday".to_string()),
                ),
                gold_row(
                    "e1",
                    "status",
                    Some("status"),
                    model::TypedGold::Text("design approved".to_string()),
                ),
            ],
            &[
                ("e1", "design approved this week"),
                ("e2", "the draft lands by Friday"),
            ],
        );
        let predictions = model::Predictions {
            facts: vec![
                fact(
                    "e1",
                    "deadline",
                    Some("2026-01-06"),
                    None,
                    "6 January 2026",
                    &[],
                ),
                fact(
                    "e1",
                    "status",
                    None,
                    None,
                    "design approved",
                    &["design approved"],
                ),
            ],
            ..model::Predictions::default()
        };
        let line = score(&predictions, &truth).facts;
        let promise = &line.promise;
        assert_eq!(
            (promise.gold, promise.recall_miss, promise.structure),
            (1, 1, 0)
        );
        let status = &line.status;
        assert_eq!(status.evidence_ok, 1);
        assert_eq!(line.deadline.gold, 0, "non-gold facts never widen gold");
    }

    #[test]
    fn facts_evidence_miss_status_fails_the_body_audit() {
        let truth = facts_truth(
            vec![gold_row(
                "e2",
                "status",
                Some("status"),
                model::TypedGold::Text("signage installed".to_string()),
            )],
            &[("e2", "the signage installed this week")],
        );
        let predictions = model::Predictions {
            facts: vec![fact(
                "e2",
                "status",
                None,
                None,
                "signage installed",
                &["in production"],
            )],
            ..model::Predictions::default()
        };
        let line = score(&predictions, &truth).facts.status;
        assert_eq!((line.gold, line.recall_hits, line.exact_value), (1, 1, 1));
        assert_eq!((line.evidence_ok, line.evidence_miss), (0, 1));
    }

    #[test]
    fn facts_wrong_kind_on_a_gold_email_is_structure_and_extraneous_is_diagnostic() {
        let truth = facts_truth(
            vec![gold_row(
                "e1",
                "deadline",
                Some("deadline"),
                model::TypedGold::Date("2026-02-03".to_string()),
            )],
            &[("e1", "due 3 February 2026, and the draft lands by Friday")],
        );
        let predictions = model::Predictions {
            facts: vec![fact(
                "e1",
                "promise",
                None,
                None,
                "the draft lands by Friday",
                &["the draft lands by Friday"],
            )],
            ..model::Predictions::default()
        };
        let line = score(&predictions, &truth).facts;
        let deadline = &line.deadline;
        assert_eq!(
            (deadline.gold, deadline.structure, deadline.recall_miss),
            (1, 1, 0)
        );
        assert_eq!(deadline.recall_hits, 0, "no deadline-kind fact was stored");
        assert_eq!(line.promise.gold, 0);
        assert_eq!(
            line.extraneous, 1,
            "the promise fact passes the audit: diagnostic only"
        );
        assert!(
            !facts_perfect(&line),
            "extraneous never gates, but it is not perfect either"
        );
    }
}
