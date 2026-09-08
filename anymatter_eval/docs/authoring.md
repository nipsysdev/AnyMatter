# Authoring flow: outline → world file

The world file is authored in four gated stages. The gates exist because a
contradiction costs one edit at the outline and forty emails at the corpus.

## Stage 1 — Human outline (one page)

The author writes a plain-text outline: the cast sketch (who exists, who
collides, who is a trap), the matters, the thread set with its edge cases,
the timeline of mutable facts, and the intended calibration mix. No schema,
no ids, no dates — just the world. `scenarios/reference/outline.md` is the
outline of the reference scenario.

**Gate: human review.** The outline IS the reviewable world. Fixing a
contradiction here is a one-line edit; downstream it cascades.

## Stage 2 — LLM expansion (thinking ON, temp 0.3–0.6)

The outline is expanded into a full `world.yaml` under strict schema rules
(`anymatter_eval/src/schema/`): every entity gets ids, exact alias forms
with pinned emails, absolute dates on a total order, per-thread value
tables, sampled style slots matching the corpus distributions, lookup-rule
queries, and the coverage grid.

For any corpus beyond a handful of emails, expand in batches against the
census planner first:

    cargo run -- census scenarios/<name>/world.yaml scenarios/<name>/plan.tsv

The plan is a TSV of `address class count` lines for the next batch; the
census projects every calibration verdict (shares, floors, singleton
rate) of world + plan BEFORE any email is authored. Author the batch only
against a green plan — the calibration constraints (top-10 sender cap vs
one-timer floor vs class floors) pull against each other, and iterating a
TSV beats iterating a hundred emails. Lint after every batch; the
findings name the worklist for the next one.

## Stage 3 — Deterministic lint

    cargo run -- lint scenarios/<name>/world.yaml

Parse errors first (strict schema: unknown keys are errors), then the
check suite: referential integrity (aliases, participants, threads),
knowledge horizons (emails predate nothing they reference), value-table
consistency, trap containment, query resolvability, calibration ranges,
and the stress-case coverage grid. Every finding is named and targeted —
`<severity> <check-id> <target>: <cause>` — precisely so repairs can be
surgical.

## Stage 4 — Repair-with-cause, never full regen

Each lint finding is fixed by editing the named target in the world file.
The LLM may assist, but only with the finding text and the local section —
regenerating the whole world throws away reviewed truth. Repeat stages
3–4 until the lint is clean.

**Gate: human review of the world file.** The linter proves internal
consistency, not interestingness: the author confirms the world is worth
100+ emails before content generation (#84) freezes anything.

## Conventions

- ids carry entity prefixes (`P01` people, `O01` orgs, `PER01` personas,
  `M01` matters, `T001` threads, `E001` emails, `EV01` events, `Q01`
  queries) — the lint enforces them.
- Dates are absolute UTC instants; email dates are globally unique.
- The same-name collision is the ONLY legal shared alias form, and only
  under a shared `collision_group`.
- Answer keys are never hand-authored: every query carries a `lookup`
  pipeline executed later against the manifest.
