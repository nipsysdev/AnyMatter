# Authoring flow: outline → world file

The world file is authored through gated stages. The gates exist because a
contradiction costs one edit at the outline and forty emails at the corpus.
The **expand2** flow is the path of record; the older staged-batch flow
(`expand`, v1) is legacy, kept only as the law-validation record.

## Tools

Four subcommands:

- `cargo run -- lint [--json] <world.yaml>` — strict-schema parse plus the
  full check suite. The gate every world must pass.
- `cargo run -- census <world.yaml> <plan.tsv>` — projects the calibration
  verdicts of world + plan before emails are authored. A v1 authoring aid
  and analysis tool; not part of the expand2 path.
- `cargo run -- expand <outline.md> --name <id> [--out <dir>] [--resume]` —
  v1 staged-batch expansion. LEGACY. Its `census`/`plan.tsv`/`batches-done`
  sidecars are legacy artifacts; see `scenarios/law-validation/`.
- `cargo run -- expand2 <outline.md> --name <id> --out <dir>` — the current
  expansion path (below).

## The expand2 flow (path of record)

1. **Human outline** (one page). The cast sketch, matters, thread set with
   edge cases, timeline of mutable facts, intended calibration mix. No
   schema, no ids, no dates — just the world.
   **Gate: human review.** The outline IS the reviewable world; fixing a
   contradiction here is a one-line edit, downstream it cascades.

2. **One naming call** → `roster.json`. The model names entities only —
   people (kinds, languages, traps, collision pairs), organizations
   (domains, kinds), matters, events, the stress-case mix, and the target
   email count. It never invents structure.

3. **Deterministic skeleton.** Code mints everything structural from the
   roster + a name-derived seed: ids, counts, classes, dates, thread
   topology, traps, value tables, style slots, queries, and the coverage
   grid. Every prose field becomes a unique `{{k:slot}}` token. The model
   physically cannot drift the structure because it never touches it.

4. **One strings-only fill call.** The model receives the slot list
   (key, kind, context) and returns strings; the values are spliced into
   the tokens. Filling runs in chunks with targeted repair rounds for
   deficient slots.

5. **Lint gate.** The skeleton must be lint-clean by construction. If the
   final gate fails anyway, `roster.json` and `world-failed.yaml` are saved
   to the out dir — that pair becomes the regression fixture.

**Gate: human review of the world file.** The linter proves internal
consistency, not interestingness: the author confirms the world is worth
100+ emails before content generation (#84) freezes anything.

## Census as a planning tool (v1 authoring aid)

The census projects every calibration verdict (shares, floors, singleton
rate) of world + plan BEFORE any email is authored. In the v1 batch flow
this was the iteration loop: author a batch only against a green plan,
because the calibration constraints (top-10 sender cap vs one-timer floor
vs class floors) pull against each other, and iterating a TSV beats
iterating a hundred emails. Under expand2 the skeleton mints counts
directly, so census remains an analysis tool for inspecting an existing
world's calibration, not the expansion path.

## Repair-with-cause, never full regen

Each lint finding is fixed by editing the named target in the world file
(findings read `<severity> <check-id> <target>: <cause>` — surgical
repairs). The LLM may assist, but only with the finding text and the local
section; regenerating the whole world throws away reviewed truth.

## Regression-corpus practice

When a model-output failure surfaces (bad roster, malformed fill, dropped
keys), capture it as a fixture under `tests/fixtures/regression/` BEFORE
patching the code that handles it. The patch then lands with the test that
proves it.

## Conventions

- ids carry entity prefixes (`P01` people, `O01` orgs, `PER01` personas,
  `M01` matters, `T001` threads, `E001` emails, `EV01` events, `Q01`
  queries) — the lint enforces them.
- Dates are absolute UTC instants; email dates are globally unique.
- The same-name collision is the ONLY legal shared alias form, and only
  under a shared `collision_group`.
- Answer keys are never hand-authored: every query carries a `lookup`
  pipeline executed later against the manifest.
