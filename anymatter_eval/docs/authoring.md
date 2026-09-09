# Authoring flow: outline → world file

The world file is authored through gated stages. The gates exist because a
contradiction costs one edit at the outline and forty emails at the corpus.
The `expand` command (skeleton-by-code, below) is the only expansion
path; the staged-batch flow it superseded is retired (its post-mortem
lives in docs/research/expander-synthesis.md). The worked example on
disk is `scenarios/northlight-machine/` — its outline.md, roster.json,
and world.yaml show every stage's output.

## Tools

Three subcommands:

- `cargo run -- lint [--json] <world.yaml>` — strict-schema parse plus the
  full check suite. The gate every world must pass.
- `cargo run -- census <world.yaml> <plan.tsv>` — projects the calibration
  verdicts of world + plan before emails are authored. A planning and
  analysis tool; not part of the expansion path.
- `cargo run -- expand <outline.md> --name <id> [--out <dir>]` — outline to
  world file (below).
- `cargo run -- generate <world.yaml> [--dry-run] [--out <dir>]
  [--concurrency N]` — world file to generated email bodies (below).

## The expand flow

1. **Human outline** (one page). The cast sketch, matters, thread set with
   edge cases, timeline of mutable facts, intended calibration mix. No
   schema, no ids, no dates — just the world.
   **Gate: human review.** The outline IS the reviewable world; fixing a
   contradiction here is a one-line edit, downstream it cascades.

 2. **One naming call** → `roster.json`. The model names entities only —
    people (kinds, languages, traps, collision pairs), organizations
    (domains, kinds), matters, events, the stress-case mix, and the target
    email count. It never invents structure. A drawn roster that fails
    `validate_roster` is redrawn (bounded retries); each failed draw is
    saved as `roster-failed.json` in the out dir — delete it after the
    run unless it is a NEW failure class, in which case capture it as a
    fixture first (see regression-corpus practice below).

3. **Deterministic skeleton.** Code mints everything structural from the
   roster + a name-derived seed: ids, counts, classes, dates, thread
   topology, traps, value tables, style slots, queries, and the coverage
   grid. Every prose field becomes a unique `{{k:slot}}` token. The model
   physically cannot drift the structure because it never touches it.

4. **One strings-only fill stage.** The model receives the slot list
   (key, kind, context) and returns strings; the values are spliced into
   the tokens. Filling runs in chunks with targeted repair rounds for
   deficient slots.

5. **Lint gate.** The skeleton must be lint-clean by construction. If the
   final gate fails anyway, `roster.json` and `world-failed.yaml` are saved
   to the out dir — that pair becomes the regression fixture.

**Gate: human review of the world file.** The linter proves internal
consistency, not interestingness: the author confirms the world is worth
100+ emails before content generation (#84) freezes anything.

## Content generation

`generate` turns a reviewed world file into email bodies, one LLM call
per email. The model never sees structure decisions: each call gets a
self-contained spec card (exact participant forms, required and
forbidden literals, minted OTP codes, style slot), a world-derived
context pack (cast directory, visible timeline, thread state from the
world file — never from generated prose), the sender's persona dossier
only, and one provenance-stripped exemplar for grounding.

- **Dry-run** (`--dry-run`) renders every prompt under `<out>/prompts/`
  with zero API calls. Review these before spending the one-shot
  generation budget.
- **The run** generates one email per call (GLM 5.3, thinking off,
  temp 0.9), parallel across threads; a thread's emails run in order so
  each reply sees its parent verbatim. Failing drafts are repaired with
  the named defect quoted back (max 3 attempts), then flagged for human
  attention — the run never aborts on one email. Bodies land in
  `<out>/bodies/E###.json` as they finish, so an interrupted run
  resumes from disk; delete a body file to force regeneration.
- **After the loop** the corpus pass checks trap containment, persona
  bleed, and diversity floors (length fidelity, distinct-2, same-sender
  near-duplicates, greeting variety), regenerates the worst offenders
  once with their nearest neighbors as negative examples, and runs the
  answer-key gate (every query lookup must resolve). Exit 0 only when
  nothing is flagged and every floor passes. Where a fact can be
  paraphrased past string matching (the French thread is the known
  case), the email is flagged rather than machine-judged; an entailment
  fallback exists as a deliberate future addition if the flag queue
  gets noisy.
- **Freezing is a human decision**: bodies are generated exactly once,
  reviewed, then committed together with the scenario. The harness
  never calls GLM afterwards; the RFC 5322/mbox formatting and the
  manifest are deterministic downstream layers.

## Stress switches

The roster's `stress` list gates optional structures: `fork`, `broken`,
`collision`, `french`, `ooo`, `list_post` switch their structures on;
`chain` is **required** — the value-history queries (final value,
value-before-last-change) read the value tables only the chain thread
mints, so a chain-less roster is rejected at validation rather than
failing the richness floor after generation.

Structures the calibration math depends on — DSN bounces, the spam
trio, ESP-receipt footers, revive pairs — mint automatically from
roster shape; there are no switches for them. Flipping them off would
break the census guarantees, so no tag may promise it.

Partial-spectrum worlds (classification-only flooded inboxes, alias
mazes with no evolving facts) were considered and are not supported:
every world exercises all five eval dimensions. Revisit if the harness
grows targeted runs — that would need a declared-axes field so the
richness floor scales explicitly, never silently.

## Census as a planning and analysis tool

The census projects every calibration verdict (shares, floors, singleton
rate) of world + plan BEFORE any email is authored. The calibration
constraints (top-10 sender cap vs one-timer floor vs class floors) pull
against each other, and iterating a TSV beats iterating a hundred emails.
The expander mints counts directly, so census is not part of the expansion
path — it remains the tool for inspecting an existing world's calibration
or planning manual additions.

## Repair-with-cause, never full regen

Each lint finding is fixed by editing the named target in the world file
(findings read `<severity> <check-id> <target>: <cause>` — surgical
repairs). The LLM may assist, but only with the finding text and the local
section; regenerating the whole world throws away reviewed truth.

## Regression-corpus practice

When a model-output failure surfaces (bad roster, malformed fill, dropped
keys), capture it as a fixture under `tests/fixtures/` BEFORE patching the
code that handles it. The patch then lands with the test that proves it.

## Conventions

- ids carry entity prefixes (`P01` people, `O01` orgs, `PER01` personas,
  `M01` matters, `T001` threads, `E001` emails, `EV01` events, `Q01`
  queries) — the lint enforces them.
- Dates are absolute UTC instants; email dates are globally unique.
- The same-name collision is the only shared alias form the generator
  mints today, and only under a shared `collision_group`. The linter
  also accepts shared-surname forms — a planned second kind (two
  people sharing a surname alias as an entity-resolution axis); it is
  reserved, not yet generated.
- Answer keys are never hand-authored: every query carries a `lookup`
  pipeline executed later against the manifest.
