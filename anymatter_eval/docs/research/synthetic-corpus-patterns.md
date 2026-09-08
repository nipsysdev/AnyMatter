# Research: synthetic corpus generation patterns for extraction/classification evals

Compiled 2026-09-08 (web research session; Brave search + direct fetches, all sources
visited). Scope: how practitioners generate synthetic email/text corpora with full
ground truth, and what that implies for AnyMatter's world-file harness.

## 1. Prior art on synthetic email corpora

| System | Corpus | Architecture | Ground truth |
|---|---|---|---|
| Enron corpus (Klimt & Yang, ECML 2004) | ~500k real emails, 150 users | Real data, no synthesis | Folder labels from the users; thread structure weak (few `In-Reply-To` headers in the corpus) |
| Avocado corpus (Oard et al., SIGIR 2015) | ~1M real emails, 279 accounts of one defunct company | Real data; the "other Enron" for privacy-sensitive research | Archival accounts, not task labels |
| Enron-Spam / TREC-07 / CEAS-08 / Nazario | Spam/ham + phishing | Derived subsets of real mail | Labels by construction (source = class) |
| LangChain Email Extraction benchmark | 42 real emails from a Gmail mbox | Real data + hand cleanup; script to re-extract from any `.mbox` | Hand-labeled JSON (sender, tone, topic, action items); scored by LLM-judge + edit distance |
| Phishing stylometry corpus (Gutierrez et al., Front. Big Data 2026) | 4,986 LLM phishing emails | Template + slot hybrid: fixed prompt template, slots (persona/hook/action) sampled **by code** from fixed lists with a seeded RNG; LLM writes only the email text | Label = slot assignment (category, model); 5-stage automated QC (format, refusal, length, near-dup) |
| Cosmopedia (HuggingFace, 2024) | 30M docs / 25B tokens | Prompt-scaffold generation: (seed topic from web clusters) x (persona/audience) x (style) x (format); LLM writes all content | No task labels; dedup < 1%, decontamination pipeline |
| Persona Hub (Ge et al., arXiv 2406.20094) | 1B personas -> math/instructions/NPCs/tool defs | Persona-conditioned single-item generation; persona is the diversity carrier | Task-specific, mostly model-judged |
| MDBench (Peper et al., ACL 2025 Findings, arXiv 2506.14927) | Multi-doc QA sets | Structured seed knowledge -> **LLM-assisted edits inject MD-specific challenges** -> render to natural text + QA | QA answers known from the edited structure |
| MemoryDocDataSet (arXiv 2606.04442) | 50 "micro-worlds", 1,000 QA | Config-driven pipeline: 3-5 personas + **temporal event graph spanning months** + real long docs + multi-session conversations | Answers from the event graph; quality gated by self-consistency (median Cohen's kappa 0.634) |
| CorporateBench (Hamilton et al., arXiv 2608.27391) | 263,466 synthetic corporate emails across 4 companies (12-10,000 employees) | **KB-first procedural simulation**: ontology (Turtle/OWL) -> hierarchy + 90-day task/meeting simulation + end-of-quarter reorg -> LLM only annotates entities with names/properties and in-fills email text around canned "evidence strings" | Exact: graph queries (SPARQL) over the KB; QA from 250 human-written templates with KB-filled placeholders — never LLM-generated answers |
| StateGen (arXiv 2606.16307) | 64,698 tool-use conversations | Four-role LLM loop (user sim, agent, tool sim, judge) + **authoritative state manager** holding the structured world state | Judge-scored against the state object; "backend-is-truth" invariant |
| Mail-server simulators (GreenMail, Mailpit/MailHog) | n/a (transport, not content) | In-process SMTP/IMAP servers for client tests | n/a — relevant only if the harness ever needs to serve the inbox over IMAP |

Three architectures recur:

1. **Full-corpus LLM generation** (Persona Hub, most early agent benchmarks). Flexible,
   weakest guarantees — CorporateBench's related work puts it bluntly: datasets built
   by prompting have "problematic ground truth because there is no single method for
   guaranteeing LLM output will match all desired characteristics", which is exactly
   AnyMatter's observed failure classes (counts ignored, classes drift, ids invented).
2. **Template + LLM hybrid** (phishing corpus; Cosmopedia's scaffolds): code samples
   slots from closed lists, LLM renders text. Cheap, label-exact, but documents are
   mostly independent — no cross-document world.
3. **KB/world-first, LLM in-fills** (CorporateBench, MemoryDocDataSet, MDBench):
   a procedurally generated structure (knowledge base / event graph) is the ground
   truth, and the LLM only writes the natural-language surface. This is the only
   family that delivers both inter-document consistency and exact labels at scale.

Note: "Nadav's synthetic gmail evals" (mentioned in the task brief) could not be
located via search — no matching blog/paper/repo surfaced; the closest practitioner
art is Hamel Husain's eval guides and the LangChain mbox-based extraction eval.

## 2. Personas + programmatic scaffolding: LLM writes text, code owns structure

This is now the dominant published pattern, with consistent reported wins:

- **CorporateBench** is the strongest evidence. All structure — sender, recipients,
  dates, thread topology (relationships), topic mix, class of fact revealed — comes
  from the KB; the LLM (Claude Haiku) does exactly two jobs: name/annotate entities
  (step 5 of 6), and in-fill email prose *around* pre-written "evidence strings"
  (a pool of 3,217 strings per relationship type and temporal bound). Consistency
  is guaranteed "because the graph can be reconstructed from all documents sampled
  from it", and arbitrary scale because documents are templated.
- **Phishing corpus**: three slots sampled by seeded code from 4x4x4 per-category
  lists; the slot assignment *is* the metadata; fully automated filtering removed
  only 9 near-duplicates out of ~5k generations — when the LLM's job is only prose,
  its failure rate is tiny and machine-catchable.
- **Hamel Husain's eval guide** (hamel.dev): generate test inputs from
  (persona x scenario x feature) combinations, but keep the system-side facts —
  "assumptions" like "order #1234567890 does not exist in the system" — in code/DB
  so the eval outcome stays deterministic. Hex's quote: LLMs are "surprisingly good"
  at diverse inputs; nobody lets them own the metadata.
- **StateGen** names the invariant: an authoritative state manager "enforces a
  backend-is-truth invariant that eliminates the dominant class of tool-call
  hallucinations **by construction**". The state manager never speaks; it only
  arbitrates.
- **PPol** (arXiv 2605.12894) pushes it furthest: the LLM's evolutionary search
  outputs a *Python generator* for personas, which then deterministically produces
  the population. The LLM writes code; code writes data. Blinded annotators rated
  PPol users human 80.4% of the time vs ~44% for baseline simulators.
- Where the LLM *must* emit structure, **constrained decoding** (Outlines, Willard &
  Louf, arXiv 2307.09702; xgrammar et al.) makes schema violations impossible at
  the sampling level rather than catching them after — cheaper than lint-and-retry.

Reported results across these: CorporateBench gets exact labels + inter-doc
consistency at 230k-document scale; the phishing corpus got label-exact 5k emails
with zero refusals and 0.18% near-dup loss; StateGen's hallucination scores hit
9.66/10. Nobody reports success asking the LLM to *also* produce the census counts,
class assignments, or cross-references.

## 3. Multi-document consistency (the "knowledge horizon" problem)

Three techniques, usually layered:

**Timeline-first generation.** Build the event/relationship log before any text.
CorporateBench simulates 90 days of tasks and meetings; every relationship carries
temporal bounds (start/end dates), and end-of-quarter reorgs mark old `MemberOf`
edges with end dates — deliberately, "so that not all MemberOf relationships are
valid at the end of the quarter", forcing multi-document temporal reasoning.
Evidence strings are split by which bound they reveal ("onboarding materials today"
= WorksOn began). The knowledge horizon per email falls out mechanically: an email
dated t may only reveal facts whose [start, end) contains t. MemoryDocDataSet uses
the same backbone ("a temporal event graph spanning months") for its micro-worlds.
This is narrative-generation wisdom applied to corpora: DOC (Yang et al., ACL 2023,
arXiv 2212.10077) showed a detailed hierarchical outline + a controller that checks
passages against it beats recursive re-prompting by +22.5% plot coherence — plan in
structure, verify text against plan.

**Per-entity / authoritative state.** StateGen's state manager updates a structured
world-state object after every turn; Generative Agents (Park et al., arXiv
2304.03442) does the memory-stream + reflection version for long-horizon character
consistency. The pattern: no generator ever sees "the whole world implicitly";
each sees the projected state relevant to it, and one authority mutates state.

**Post-hoc validation + repair.** CorporateBench validates the serialized KB
against the OWL ontology (no constraint violations) and human-validates sampled
emails against *inverted* evidence strings (negated versions as negatives —
reviewers recovered the intended relationship 76.2% of the time, an honest measure
of label identifiability). MemoryDocDataSet and MDBench both filter on LLM
self-consistency across prompt variants; CoVe (Dhuliawala et al., arXiv 2309.11495)
is the generic draft->verify->revise scaffold when no structure exists to check
against. Consensus: repair is a *filter or targeted regen*, never a full
regeneration (regenerating throws away reviewed truth — the same reasoning as
AnyMatter's stage-4 rule).

## 4. Calibration realism: match measured distributions *before* generating content

- **CorporateBench** samples topics from a **Dirichlet(α=0.75)** over 6,000 topics
  explicitly "to mimic real-world distributions where topic frequency is
  non-uniform"; formats headers/signatures "modeled on the Enron corpus" for
  structural realism; team/department sizes are log-scaled against real-world
  ranges; the 10% end-of-quarter hiring rate is a distribution choice with an eval
  purpose. Metadata first, prose second.
- **Phishing corpus** matched the *token-length band* (30-500) and stratified source
  quotas (CEAS 1500 / TREC 1500 / Nazario 1000 / Nigerian 750 / Enron 250) on the
  human side before assembling the balanced 1:1 corpus — balancing decisions made
  at the sampling layer, not corrected afterward.
- **Cosmopedia** controls the audience x style x format mix explicitly and monitors
  duplicate rates as the distribution knob, after finding that naive prompt tweaks
  ("for college students") did NOT shift the output distribution enough — you have
  to make the scaffold carry the distribution.
- **MatrAIx** (arXiv 2608.04205) calibrates a persona population "toward selected
  real-world demographic distributions" with contradiction checks + dedup —
  calibration as an explicit post-pass over a population, applicable to sender
  concentration profiles.
- Ground truth for what real inboxes look like: Enron corpus stats (distributional
  disproportion of mail per user — a few accounts dominate; most mail grouped in
  short threads) and enterprise reply-behavior studies (Yang et al., "Characterizing
  and Predicting Enterprise Email Reply Behavior", SIGIR 2017; reply latency is
  heavy-tailed, cf. Barabasi's bursty human dynamics work). These are the measured
  distributions a calibration profile should encode: sender concentration
  (Zipf-like), thread-length skew (mostly 2-message threads), class imbalance,
  time-of-day/weekday structure.

The consistent finding: distribution-matching works when it is a *sampling
precondition* (choose counts/classes/dates first, then fill content), and fails
when it is a *post-hoc filter* on generated content (you reject prose that was
already written for the wrong shape).

## Recommendation for AnyMatter

The current stage-2 asks GLM 5.3 to *both* invent the world and satisfy census
arithmetic + referential constraints. Every source found says: split those jobs.
Concretely, inverting the pipeline:

1. **Code builds the world skeleton; the LLM expands text only.** Stage 2 becomes:
   the census planner + RNG (seeded) emit the full structure — entity records with
   ids, alias/collision groups, thread topology, email dates, sender classes,
   per-thread value tables, trap placements, knowledge-horizon windows. The LLM is
   prompted per-email (or per-entity) to write names, personas prose, subjects, and
   bodies *around* the facts it is handed — CorporateBench's evidence-string in-fill
   pattern. Census counts become exact by construction; drift and id invention
   become impossible rather than lint-detectable. The strict schema survives as the
   *output* format of code, not the *target* of the model.
2. **Encode knowledge horizons as temporal bounds on facts.** Give every mutable
   fact [start, end) in the world file (CorporateBench's relationship bounds,
   MemoryDocDataSet's event graph). Email E_k's prompt receives only facts valid at
   its timestamp; the existing horizon lint then verifies the prose didn't smuggle
   in future facts (scan for entity names/matters outside the provided set).
3. **Plant traps as code edits on the structure** (MDBench's move): same-name
   collision groups, stale references across a matter's rename, near-duplicate
   sender addresses — all placed deterministically by the generator, so the trap's
   ground truth is exact.
4. **Sample calibration metadata from a measured profile before any prose**: sender
   concentration, thread-length distribution, class balance, date/time patterning
   encoded once as a sampling profile (Dirichlet/Zipf knobs a la CorporateBench),
   with the census planner validating the projection — this keeps the current
   plan-TSV-then-author loop, but the plan now *determines* the batch instead of
   constraining the model.
5. **Keep lint + repair-with-cause, retargeted**: structural lint becomes an
   assertion suite over code output (cheap, always green), and the LLM-facing lint
   narrows to prose checks — evidence-string presence, forbidden-entity mentions,
   duplication. Constrained decoding is worth adding when structured fields are
   still model-written (aliases, addresses) so schema errors can't occur.

Biggest architectural hint: **stop asking the model to satisfy constraints; arrange
the pipeline so the constraints are already satisfied when the model is invoked**
(StateGen's "backend-is-truth by construction"). Every converging system found does
exactly this inversion.

## Sources

- Klimt & Yang, "The Enron Corpus: A New Dataset for Email Classification Research", ECML 2004 — https://nl.ijs.si/janes/wp-content/uploads/2014/09/klimtyang04b.pdf
- Enron overview + derivatives — https://wacclearinghouse.org/jwa/corpora/enron/ ; https://snap.stanford.edu/data/email-Enron.html
- Oard et al., "The Avocado Research Email Corpus", SIGIR 2015 (archived, UMIACS)
- LangChain Email Extraction benchmark — https://langchain-ai.github.io/langchain-benchmarks/notebooks/extraction/email.html (data: github.com/jacoblee93/oss-model-extraction-evals)
- Gutierrez, Villegas-Ch, Govea, "Cross-model evaluation of phishing detectors against LLM-generated emails", Front. Big Data 2026 — https://pmc.ncbi.nlm.nih.gov/articles/PMC13504170/
- Ben Allal et al., "Cosmopedia" — https://huggingface.co/blog/cosmopedia
- Ge et al., "Scaling Synthetic Data Creation with 1,000,000,000 Personas" — https://arxiv.org/abs/2406.20094
- Hamilton et al., "CorporateBench" — https://arxiv.org/abs/2608.27391 (data: huggingface.co/datasets/epiq-ai-labs/corporatebench)
- Xie et al., "MemoryDocDataSet" — https://arxiv.org/abs/2606.04442
- Peper et al., "MDBench", ACL 2025 Findings — https://arxiv.org/abs/2506.14927
- Khedar et al., "StateGen" — https://arxiv.org/abs/2606.16307
- Chopra et al., "Beyond Cooperative Simulators (PPol)" — https://arxiv.org/abs/2605.12894
- "MatrAIx" — https://arxiv.org/abs/2608.04205
- Yang, Klein et al., "DOC: Improving Long Story Coherence With Detailed Outline Control", ACL 2023 — https://arxiv.org/abs/2212.10077
- Park et al., "Generative Agents" — https://arxiv.org/abs/2304.03442
- Dhuliawala et al., "Chain-of-Verification Reduces Hallucination" — https://arxiv.org/abs/2309.11495
- Willard & Louf, "Efficient Guided Generation for LLMs" (Outlines) — https://arxiv.org/abs/2307.09702
- Husain, "Using LLM-as-a-Judge For Evaluation" — https://hamel.dev/blog/posts/llm-judge/
- Yang et al., "Characterizing and Predicting Enterprise Email Reply Behavior", SIGIR 2017 — https://www.microsoft.com/en-us/research/wp-content/uploads/2017/04/sigir17a.pdf
- GreenMail — https://github.com/greenmail-mail-test/greenmail ; Mailpit — https://github.com/axllent/mailpit
