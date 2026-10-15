# Story #170 — implementation spec (eval GUI ask answers live)

Story: Taiga #170, shape locked with Xav 2026-10-15. Single "last-answered pair" slot, overwritten only when the NEXT answer lands; never switches to the in-flight question (the #159 now-line already shows what's being worked). Run records remain the history; the card dies at run end per the #158 lifecycle. The main app is UNTOUCHED — the router tool already rides the AskEnvelope wire and the eval reader tolerates-and-drops it (client/docs.rs:730); this story keeps it instead.

## Slice 1 — eval engine (files: anymatter_eval/src/run_card.rs, anymatter_eval/src/client/runner.rs, anymatter_eval/src/client/docs.rs)

1. `RunCardAskLast` struct: qid (bounded), question (bounded), answer (bounded sentence), `value: Option<AskValueDoc>` (kind + date/number/text payload — reuse the AskFormValueDoc shape family from docs.rs:332-344), tool (bounded string), lang (en/fr). New card field `ask_last: Option<RunCardAskLast>` — ADDITIVE, RUN_CARD_VERSION stays 1 (no breaking shape), twin the MAX_STRING_BYTES bounding on every string field like the existing fields do (run_card.rs:207).
2. Card method `set_ask_answer(...)` writing the field (never cleared by AskGuard — it must survive the ask-loop exit and later phases until the card's own death; the existing ask now-line clearing stays exactly as is).
3. Hook: client/runner.rs after the AskRecord push (~:417, before progress.asks) — extract sentence + form value + tool from the envelope and call set_ask_answer once per answered question.
4. docs.rs: add `router` to the eval-side AskEnvelope doc struct (serde default, optional — the app already emits it; today it is silently dropped). Extend/adjust the tolerance test at :730 to also pin that the tool SURVIVES parsing now. Derive the tool string from the router decision the envelope carries; when absent, fall back to a shape label derived from form+outcome (record.rs:41-47 precedent) — never block the card write on a missing field.
5. Tests (existing style in run_card.rs mod tests): the pair flows through the card and survives the AskGuard clear (extend `live_facts_and_the_ask_marker_flow_through_the_card` or add a sibling); string bounding caps a hostile-long answer; a fresh card has ask_last None. Keep every listed keep-green test green (the ask guard test :837, caps :782, host_gate.rs:46 fixture, run_cli.rs:68 isolation).

## Slice 2 — GUI stack (files: anymatter_eval/gui/src-tauri/src/runcards.rs, anymatter_eval/gui/src/modules/engine/types.ts, gui/src/modules/... render sites + tests)

1. runcards.rs (the reader twin — moves with the writer per the spine law): parse the new field, version-gate as today, extend bound_card_size to cap it (ask cap precedent :198-200), republish on runs://live unchanged.
2. types.ts: wire type for ask_last beside `ask` (:198).
3. Render: in the Launch page PhaseDetail ask area (Launch.tsx:337-344) — the last-answered pair beneath the in-flight question: question line, answer line under it, value chip (Measure-chip visual language: muted label + tabular-nums value, Launch.tsx:294-329) + tool badge in the same language; FR answers render as-is (lang carried). App.tsx top strip (:317-333) keeps showing the in-flight question — the strip is the now, the launch card is the freshest completed answer. Swap only when a new ask_last arrives (the poller's natural cadence); render nothing when ask_last is null (pre-first-answer).
4. Tests (card(overrides) fake pattern — nowLine.test.ts:5, live.test.ts:16, Launch.test.tsx): pair renders from a faked card; absent ask_last renders nothing and doesn't break the ask step-line; a second card with a new pair replaces the first (swap-on-answer); a hostile-long answer string is truncated by the reader bounds before render.

## Verification (manager-run)

1. Bar per skills/anymatter-refactor-verification (read from disk): eval crate suite + GUI suite + workspace + tsc + fmt + clippy + root vitest untouched-by-design (verify no accidental root files).
2. Live-fire: the fake-SwiftLM integration run (anymatter_eval/tests/run_cli.rs harness pattern) drives a full pipeline and the card assertion pins the ask_last pair end-to-end — the card write path is identical under fake and real model execution, so the deterministic integration run is this story's real-run gate (pass condition set in advance: card carries the last-answered pair with value + tool after the ask phase; guards/traps unaffected).
3. Panel: five lenses scoped to this diff, then the standard delta loop.
