# Story #17 — Typed facts at ingest (spec)

KB-first law: extraction writes typed facts into the store when mail arrives; ask
later reads them and never re-browses mail at question time. This story builds the
knowing half. Locked with Xav 2026-10-10 (#157 brainstorm).

Hard gates: zero invented facts (every stored fact carries verbatim evidence,
checked at write time); values exact, no partial credit. Numeric coverage targets
are set AFTER the first honest frozen-corpus measurement, together with Xav.

## Fact kinds and typed values

| kind | typed value | storage | example |
|---|---|---|---|
| deadline | date | `value_date` ISO `YYYY-MM-DD` | "6 January 2024" → 2024-01-06 |
| amount | number | `value_number` canonical decimal text | "$1,840.00" → 1840.00 |
| promise | text (+optional date) | `value` = verbatim promise clause; `value_date` when a by-date parses | "the annual-report draft will be delivered by 8 May 2026" |
| status | text | `value` = verbatim status clause (normalized whitespace) | "design approved" |

- Division of labor: the MODEL finds the sentence (verbatim span) and the raw
  value phrase; CODE types the value. Unparseable date/amount candidates are
  refused (not stored) — precision over recall.
- `value_number` canonical form: no thousands separators, `.` decimal separator,
  optional leading `-`. Comparison at grading is numeric.
- `value_date` is day precision ISO. Comparison at grading is day equality.
- Currency: parsed and kept in the fact's TEXT `value`/predicate context when
  present; no separate currency column (corpus gold has no currency).

## Schema (migration v27, next free)

```sql
ALTER TABLE facts ADD COLUMN value_date TEXT;
ALTER TABLE facts ADD COLUMN value_number TEXT;
ALTER TABLE messages ADD COLUMN typed_facts_version INTEGER;
```

`typed_facts_version` is the per-pass stamp for the typed-facts sweep (same shape
as `messages.body_version`): a message is claimable when
`typed_facts_version IS NULL OR typed_facts_version < TYPED_FACTS_VERSION`.
`EXTRACTION_VERSION` (3) is NOT bumped — layers already done never re-run. This
also keeps story #55's sequencing trigger (template-economy work before a full
re-extraction pass) un-fired; the typed pass is new work, not a re-run, and #55's
future content-addressed cache can wrap this pass cleanly.

## Write path

`record_verified_fact_tx` (store/kb/facts.rs) gains typed fields on
`VerifiedFactIn` (`value_date`, `value_number`) and writes them in the 16→18
column INSERT. The existing evidence gate (verify_evidence → quote_in_body,
whitespace-normalized substring) is unchanged and remains the only way typed
facts enter the store.

Supersession (deadline moved in a reply = new version, latest wins, history
kept): when a typed fact is recorded for (subject entity, kind, predicate), any
earlier-message fact with the same key is superseded — status → `superseded`,
`valid_to_unix_ms` = the new fact's `valid_from_unix_ms`. Existing
message-scoped supersession stays. The latest-wins current read is `status !=
'superseded'` ordered by `valid_from_unix_ms`; history is never deleted.
A later message moving a date earlier leaves `valid_to_unix_ms <
valid_from_unix_ms` on the superseded row; latest-wins reads order by
`valid_from_unix_ms` and must not assume ordered windows (load-bearing note
for #157).

## Date parsing (parse_date_form extension)

Add the forms the corpus actually uses (and their FR/EN mirrors), anchored like
existing forms to the message year when no year is present:

- `D Month YYYY` EN day-first: "8 May 2026", "31 December 2023" — dominant corpus form.
- `D mois YYYY` FR day-first: "10 avril 2025".
- `Month D, YYYY` US style: "May 8, 2026" (realistic, zero occurrences in corpus).

Out of scope (no gold, ambiguous): weekday-only ("by Wednesday"), relative past
("7 février dernier"), bare `Month D`.

## Amount parsing (new module `store/facts/amount.rs`)

Pure function: `parse_amount(text: &str) -> Option<ParsedAmount>` with
`ParsedAmount { number: String /* canonical decimal text */, currency: Option<&'static str> }`.

Covers (all unit-tested): symbol prefix/suffix `$ 1,840.00` / `1 250,50 €`;
codes EUR/USD/GBP/CHF (+ space); EN thousands `,` + decimal `.`; FR thousands
(space/NBSP) + decimal `,`; CHF apostrophe thousands `2'300`; bare integers
("the balance is 980"). No float arithmetic — string canonicalization only.

## Extraction pass (`TYPED_FACTS_VERSION = 1`, separate from layer1 v3)

One focused model call per message (all four kinds in one prompt — cheaper than
four passes; "four passes" = four code-side kind handlers). New tick
`typed_facts_tick` claiming one body-ready message below the stamp, called from
the existing loops (ingest spawn + headless drain) on cadence.

Model output contract (strict→lenient parse ladder, same as layer1): JSON array
of `{ kind, span, value_text }` — span is a verbatim substring of the body,
value_text the raw value phrase inside it. Code then: kind-dispatch typing
(date → parse_date_form; amount → parse_amount; promise/status → normalized
clause), then `record_verified_fact_tx` (which enforces the evidence gate and
supersession). Refusals (unparseable value, evidence miss) are counted in
telemetry, never stored.

Backfill: the stamp sweep covers already-mirrored mail incrementally (claim on
cadence below a rotating cursor, empty-claim rotates) — same law as
`body_backfill_tick`.

## Wire surface (additive, three-surface law)

- LabelsDoc `FactLabel` (headless/labels.rs): add `value_date`, `value_number`
  (`#[serde(default)]`, additive — schema_version stays 1).
- LabelsDoc `versions` block: add `typed_facts: u64` (default 0).
- Eval client mirror (anymatter_eval/src/client/docs.rs): additive decode.

## Eval side (grading growth, not re-grading; #147 ask grading untouched)

- Manifest: new table `fact_gold(email_id, thread_id, position, key, kind, value)`
  rendered from world.yaml by walking thread emails' `value_refs`.
  `SCHEMA_VERSION` 4 → 5. Corpus mail stays frozen — this is gold annotation
  only, all of it already authored in world.yaml.
- Gold-key → app-kind join is fixed: `deadline→deadline`, `balance→amount`,
  `promise→promise`, `status→status`. Join key is the corpus email
  (rfc_message_id ↔ manifest email id).
- Grading per kind (deadline/amount/promise/status), per gold row:
  - recall: a stored fact exists on that email with the mapped kind;
  - exact-value: stored typed value equals gold (dates day-equal, numbers
    numeric-equal, text exact);
  - evidence audit: stored evidence appears (ws-normalized) in that email's body.
- Failure decomposition per kind: structure (fact present, wrong kind/type) /
  value (right kind, wrong value) / evidence (value right, span not in body).
  Extraneous non-gold facts that pass the evidence gate are reported as a
  diagnostic count, not a gate.
- Oracle mints a perfect fact set from fact_gold (typed value from gold,
  evidence = a real corpus-body window containing the value) — the report card
  must hit perfect on it.
- Report card: additive fact-agreement section.

## Checkpoint procedure

Real-model run on the frozen corpus (`cargo run -- run northlight-machine`,
~23 min, backgrounded), then per-kind recall / exact-value / evidence numbers
with the structure-vs-value-vs-evidence split, brought to Xav to set targets.

## Out of scope

Ask-side consumption (#157); #119 listing tool + Wise fixture; count banding
(#111); matter summaries (#16); person book (#53/#146); weekday/relative-past
date forms; typed answer shapes on corpus questions; any corpus-mail reshaping.
