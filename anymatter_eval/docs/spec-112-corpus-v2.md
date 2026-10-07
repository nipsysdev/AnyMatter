# Spec — #112 Corpus v2: Fair Questions, Realistic Mail

Status: draft for Xav's review · Brainstorm session 2026-10-07 · Story: "Eval: strict-tier questions must be fairly answerable (matter anchoring + question vocabulary; corpus v2)"

---

## 1. Problem, re-diagnosed

The frozen northlight-machine corpus asks strict-tier questions whose gold answers are not recoverable from the mail text (Q03 "How many emails inform Halcyon rebrand?" — gold 11→12; Q07 threads; Q05/Q06/Q08 use vocabulary the mail never uses: "purchase" vs "receipt").

The 2026-10-07 two-sided study re-diagnosed the root cause:

- **The mail is not under-anchored — it is over-anchored.** 94% of human-class matter-member emails carry the matter name/token (M02/M03 100%, M01 83%). Real mail: 65% explicit body anchor (strict lower bound), 23% reply-chain-only, 10% unanchored.
- **The failure was question wording**: Q03 demands co-occurrence of two terms ("halcyon" AND "rebrand") that members carry individually; a conjunction search finds 3 of 12.
- **The exam lacked a comprehension orientation**: nothing prevented questions a pattern-match could answer; nothing required the system to *read*.
- **Texture unrealism is real but confined**: greetings everywhere, sign-offs everywhere, no throwaway subjects, tight length band, zero messiness, one shared voice (details §3).

## 2. Laws (session decisions, Xav)

1. **Fairness law.** Every answer must be derivable by a careful reader of the messages — through varied evidence, never by pattern alone. *Fair to a reader, hard for a regex.*
2. **Realism law.** The corpus mirrors measured reality. Never idealized for grading convenience (no label-stamping, no 100%-anchor-perfection), never de-realized for coverage. Realism fixes go writing-side (toward measured distributions); fairness fixes go question-side and verifier-side.
3. **Purpose law.** Questions test understandability of the messages. The exam must not degrade into what regex logic could answer. Question *richness* (new deep comprehension questions) is #98's lane; #112 changes wording/fairness only.
4. **Versioning law.** The v2 re-freeze is a hard boundary (§8).

## 3. The study (evidence base)

Corpora: Enron (CMU `enron_mail_20150507.tar.gz`; 517,401 parsed, 249,239 deduped; sample 1,800 = 6 role-diverse mailboxes × 300 most recent) + SpamAssassin ham (2,750 parsed, 850 sampled). Artifacts: `.study-realmail/outputs/report.md` + `aggregate_metrics.json` (gitignored, local-only; raw never enters the repo).

| Metric (human mail) | Ours (n=79) | Real (Enron interpersonal, n=224k) |
|---|---|---|
| Matter-member emails carrying anchor | 94% | 65% body + 23% chain-only + 10% none |
| Opens with a greeting | 82% ("hi" top 39%) | 84% open with nothing (bare vocative culture) |
| Signs off | 77% | 71% nothing / bare name |
| Subjects ≤2 words | 0% | 22% (mean 4.7 words, 1.6% empty) |
| Replies | 16% of human mail | thread-heavy (32% RE:) |
| New-content words, originals | median 57 (p10–p90: 33–119) | median 85 (p25–p90: 36–515, heavy tail) |
| Replies longer than originals | yes (106 vs 57) | yes (117 vs 85) — matches |
| Slang/typo markers | 0% (typo_budget pinned 0) | 6.6% (SA ham 13.9%) |
| Per-sender voice spread | bimodal lengths, uniform punctuation | 7× length spread (p10=42/p90=307), punctuation differs |

Behavioral findings: subjects within a thread stay verbatim 100% of the time; mid-thread subject rewrites ≈0%; people restate topics in the **body** (29.5% fresh same-subject sends without RE:); anchor-poor emails compensate with back-reference phrases in only 6% of cases.

Era caveat: 2001–03 corporate plaintext culture. Bare-vocative rates likely run higher than 2026 norms; RE-semantics, deal-number anchoring, and body-side restatement look era-stable. Targets in D1 take *direction* from the data with a stated 2026 adjustment — never an era clone.

## 4. Deliverables (D1–D3)

**D1 — Realism style guide.** A checked-in doc of target distributions, each with its measured anchor, era adjustment, and target range (re-derivable): greeting mix (direction: roughly half open with nothing or a bare name; "Hi/Hey" minority; "Dear" rare in personal mail), sign-off mix (majority bare-name or none), subject shapes (~1 in 5 short/throwaway; descriptive mean ~5 words), length briefs *sampled from the measured distribution* (originals median ≈85 with tail past 500; replies longer than originals), messiness budget > 0 (~5–7% of emails carry markers, unevenly distributed per persona), per-persona voice profiles (length medians drawn toward the measured 7× spread + distinct punctuation fingerprints), French share unchanged (~19%).

**D2 — Human-class exemplar packs.** `exemplars/personal/` (EN+FR) — curated specimens *written to* D1 shapes, anonymized per the existing exemplar policy (provenance headers, example.com-class domains, no real names). Gives human classes the grounding machine classes already have. Authored specimens, not copied content — no license/PII exposure.

**D3 — Reference vocabulary.** The mined phrase shapes for referring to ongoing work ("the <X> deal/project", "following up on <X>", "as discussed", "your <note> of <date>", "per our <call>", "wrt <X>", "circling back on <X>", "the <note> below") become the sanctioned cross-reference vocabulary for fill notes, plus the body-side restatement law (topics restated in bodies; subjects verbatim within threads).

## 5. Corpus v2 — same world, rewritten mail

- **Structure preserved**: roster, matters M01–M63, threads, story arcs, machine classes, French share, traps, query DSL skeleton. Topology unchanged (texture-only realism boundary).
- **All human-class bodies regenerated** under D1–D3 (generator vintage bump, §7).
- **Anchoring at the real band**: overall member-evidence rate targets the measured 65–88% range, with per-matter variation — some matters fully evidenced, some loose, a few nearly mute. The dropped idea of auto-planting anchors in the 5 current evidence-less members does **not** happen; matters keep realistic looseness. Exception: matters selected for strict-count questions must be fully evidenced *through realistic varied evidence* (a name here, a thread connection there, unmistakable content in a third) — never through uniform tokens or labels.
- **Story-decided plantings included** (from story text, 2026-09-29 and 2026-10-01 entries; additive, and themselves bound by the realism laws): #18 shapes (≥1 relation-bearing machine mail inside a matter, e.g. a café-signage order confirmation in M01 — no gold case exists today; subject-anchored human one-offs; ≥1 thin-subject email whose relation reveals later — #132's re-file gold), #131 gold (gesture marks: thank-you / congratulations / well-wishes; ≥1 multi-year recurring-matter pair for occasion tags), #119 boundary (Wise money-in/out event questions minted here).

## 6. Questions — fairness rewording only

- Strict counting questions only on fully-evidenced matters; wording uses the mail's natural reference forms — no term-conjunctions ("inform the Halcyon rebrand" → forms a reader actually encounters, e.g. "about Halcyon").
- Prose-tier questions use the corpus's own vocabulary (receipt, not purchase) — resolves the Q05/Q06/Q08 no-match family (#110 already indexed sender names).
- No new questions; depth is #98's lane (sequenced next).
- Ruling (recommended, veto at review): the refusal-plus-prose hybrid answer shape ("I don't have any messages with Bob Reyes that mention…") is intended honest behavior — keep, document in scorer docs. Scorer semantics untouched (#88 graded correctly; only corpus/questions move).
- Numbering note: story text's "Q02 hybrid" reflects pre-#94 numbering; build maps rulings to current on-disk question ids (the on-disk refusal is the trap question).

## 7. Build machinery

- **Evidence gate** (extends the existing `lookup.rs::answer_key_gate` + `lint/queries.rs` machinery): for every strict-count question, each gold member must carry a sanctioned evidence form (name/alias mention · thread connection to an evidenced message · world-authored unambiguous-content flag with a lint-verifiable proxy). ERROR at generate/lint time — a corpus whose counted answers aren't reader-derivable never freezes. This is the permanent regression machinery; nothing is re-invented.
- **Realism conformance checks** (new, in the corpus-pass family): our human-class distributions must sit inside D1 target ranges — the permanent real-mail yardstick (the meta-lesson: every existing check compared our mail only to itself).
- **One combined re-pin**: `tests/skeleton_snapshot.rs` + `tests/frozen_world.rs` + manifest expected answers move together, once. `GENERATOR_VINTAGE` 2→3 (body cache + manifest vintage stamp; stale-serve/downgrade semantics per derivation-rebuild law). SCHEMA_VERSION only if the plantings/gold require it.
- Coupling warning (from code map): `skeleton/gold.rs` GOLD const, `roster.json`, and `skeleton/queries.rs` embed matter names independently — any matter rename moves all three; prefer not renaming in v2.

## 8. Versioning & baselines (agreed policy)

- Hard boundary at the v2 re-freeze. Pre-v2 run records stay saved, labeled v1-era; nothing before is ever compared to anything after — not in reports, not in trend arrows.
- One baseline eval run on v2 establishes the new reference; drift tracking continues from there.
- #141 arrows reset to empty at the boundary and refill from same-vintage runs only (mechanically: runs carry corpus vintage; the arrow feature filters by it — exact wiring at build).
- Never: retroactive re-scoring of v1 runs against v2, deletion of v1 history. Cross-boundary comparison, if ever needed, is a labeled one-off side-by-side.

## 9. Validation & measurement plan

1. **Anchor-dependency ablation**: strip evidence from a test-only copy (share of member emails, per the ablation design), run the pipeline, measure the score drop. Informs where in the 65–88% band to set targets and how much the pipeline leans on text anchors vs threading. ~30 min model time.
2. Fairness gate green on the regenerated corpus (strict-count evidence check).
3. Realism conformance green (D1 ranges).
4. First live-eval run on v2: both original failure modes (Q03/Q07 counts; Q05/Q06/Q08 no-match literals) documented as fixed-or-moved in the run report — story AC.
5. Standard verification bar (anymatter-refactor-verification): full cargo workspace + eval suite + pins green.

## 10. Sequencing & branch

- Freeze-ratchet order (named per intake sweep): **#112 → #98 → #99 → #147 → #96**; #142 shares the freeze/tests — sequence, never parallelize edits.
- Branch at build kickoff: `feat/eval-corpus-v2-fairness`. Sprint: Phase C (window Nov 2–Dec 4).
- Study artifacts absorbed: D1 carries the numbers with provenance; `.study-realmail/` stays local/gitignored.

## 11. Acceptance criteria

- [ ] Fairness law enforced: evidence gate ERRORs on any strict-count answer lacking varied-evidence derivability; green on v2
- [ ] Realism conformance: human-class distributions inside D1 target ranges
- [ ] Anchoring band: overall member-evidence rate within the measured-real target range; per-matter variation present; strict-count matters fully evidenced via varied evidence
- [ ] Corpus v2: same world; human bodies regenerated; vintage 3; one combined re-pin; snapshot/frozen_world/manifest green
- [ ] Questions reworded per §6; scorer semantics untouched (dims/truth/oracle unchanged)
- [ ] Versioning boundary implemented (vintage-labeled runs; same-vintage-only arrows)
- [ ] Plantings present (#18 shapes, #131 gold, #119 events) and realism-lawful
- [ ] Ablation measurement run and recorded
- [ ] Both first-live-eval failure modes documented fixed-or-moved in the run report

## 12. Rulings flagged for review (recommendations, one veto each)

1. Keep the refusal-plus-prose hybrid as intended scorer behavior (document, don't change semantics).
2. M01 becomes fully evidenced through realistic varied writing so Q03 stays strict (alternative: move strict counting to a different matter).
3. D1 targets are stated ranges with era adjustments, not exact 2001-era clones.
