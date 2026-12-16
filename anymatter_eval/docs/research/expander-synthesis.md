# Expander architecture synthesis — three-perspective review

Inputs: architectural review of `src/expand.rs` (internal), structured-output
research (`structured-output-options.md`), synthetic-corpus prior art
(`synthetic-corpus-patterns.md`), plus direct API probes. All three
perspectives converge on the same verdict.

## Verdict

The live-run loop was fighting the model for jobs it is structurally bad
at. Every observed failure class (wrong field types, invented keys,
placeholder ids, count drift, constraint ping-pong) is an expected
JSON-mode failure at this output size — **z.ai has no constrained
decoding** (spec allows `response_format: text | json_object` only;
function calling is auto-only, unvalidated; verified by probe — a
`json_schema` request is ignored and answered in free text). Reliability
must come from architecture, not prompting.

## The converged architecture: skeleton by code, prose by model

Prior art: CorporateBench (arXiv 2608.27391) is near-identical to our
design space — a KB/world file where the LLM only names entities and
in-fills prose around evidence strings; ground truth derives from graph
queries, never from model output. Their consistency guarantee: "the model
physically cannot drift the structure because it never touches it."

Applied here — **invert stage 2**:

1. Code + seeded RNG emits the complete world skeleton from the outline:
   cast size, org set, thread topology (chain/fork/broken/collision mix
   from the outline's stress list), per-email classes and counts (from
   the census balancer), absolute dates (span + per-sender rhythm —
   uniqueness by construction), trap slots and their designated emails,
   value-table positions. The census becomes exact by construction; the
   "taken dates" lists, count instructions, and trap-host sidecars all
   vanish.
2. Knowledge horizons become temporal projections: every timeline fact
   gets [start, end) bounds; an email's prompt only receives facts valid
   at its timestamp. The horizon rule stops being an instruction and
   becomes a mechanical filter.
3. The model fills strings only — names, persona facts and voice
   samples, matter summaries, pinned subjects, email notes — one call
   per small fragment batch, validated per fragment, retry-with-error.
   (One EMNLP 2024 caution supports this split: strict constraints
   slightly hurt prose quality — so keep the model's voice exactly where
   we want it and nowhere else.)
4. State: append-only log of accepted fragments; `world.yaml` becomes a
   derived view (fold the log). Checkpoint surgery becomes impossible
   because the surgery target is regenerated; the three sidecars
   (plan.tsv, batches-done, trap-hosts.json) disappear.

This is also the spec-card architecture (spec cards → one email per call →
validators). The v2 expander is a special case of that generator —
build once, share.

## Measured API facts (coding endpoint, verified)

- `thinking: {"type": "disabled"}` IS honored (1.4s, zero reasoning
  content) — a research-doc claim that it is ignored did not reproduce
  here; `reasoning_effort: low` still emits reasoning. Keep our client
  as-is.
- glm-5.3-flash ≈ 35% faster than glm-5.3; transient bare-500s need
  5xx retry; long structured outputs are a known GLM malformation class.

## Scope decision

The reference scenario's acceptance criteria are met and were met before the expander work: schema,
lint, authoring flow, calibration card + coverage grid, and the
hand-built 134-email reference scenario, lint-clean. The expander
already proved the pipeline once (law-validation, 122 emails, lint-clean
— with honest scars: 0/2 traps, synthetic extra-N@ senders, reference
domain leakage).

- **Freeze** `expand.rs` as-is (tag on the branch); no further patches —
  every patch so far added a loop that interacts with the others.
- **Close out** the reference scenario + format + lint.
- **Open a follow-up story**: "Expander v2 — skeleton by code" (~the
  400-line stages-5-8 rewrite the review sketches, plus the append-only
  log). Admission ticket: one clean second machine scenario — traps
  intact, no synthetic addresses, no manual surgery. The follow-up then reuses
  the fragment-fill client for email bodies.

## Process lesson (for the skill library)

The multi-minute live-run loop was a methodology failure: each run
surfaced one failure class at ~5-minute cost. The fix — turning
accumulated failure dumps into a regression corpus — found three more
latent classes in minutes at zero API cost. Rule: any model-output
failure observed twice gets a fixture before it gets a patch; new
failure modes reproduce in tests, never in live runs.
