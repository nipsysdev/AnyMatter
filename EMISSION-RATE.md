# Router emission-rate measurement (story #66)

Instrument: `src-tauri/src/ask/emission_rate.rs` — `#[ignore]`d live test
(`ANYMATTER_MLX_BASE_URL=... cargo test --lib emission_rate_run -- --ignored --nocapture`
from `src-tauri/`). Battery: the ten northlight scenario queries (world.yaml
`queries:`) plus five chit-chat questions, three repeats each = 45 router calls
per run, temperature 0. Counts only — no answers, no raw model output (PII rule).

## BEFORE (prompt-JSON seam, 2026-09-18)

Seam measured: `complete_outcome` + `router_prompt` + `parse_router_output`
(the shipped prompt-JSON router path), SwiftLM b684 serving
`mlx-community/Qwen3.5-4B-4bit` at 127.0.0.1:53029, ROUTER_MAX_TOKENS=96.

Buckets: `clean` = reply parsed into a decision, untruncated; `degraded` =
parsed but `finish_reason == "length"`; `fallback-needed` = unparseable output
or transport error (the flow would degrade to the keyword fallback).

| group       | clean | degraded | fallback-needed |
|-------------|-------|----------|-----------------|
| northlight  | 30/30 | 0        | 0               |
| chat        | 15/15 | 0        | 0               |
| total       | 45/45 | 0        | 0               |

Run took ~176 s (~3.9 s/call). Caveat: a single fixed battery at temperature 0
is a favorable case for the prompt-JSON path — the field numbers (8–15 %
malformed at production scale, story #66 knowledge pack) come from broader
distributions; this battery is the before/after comparison baseline, not an
absolute rate claim.

## AFTER (tools seam, 2026-09-18)

Seam measured: `ToolsRouter` + `route_question` (the shipped tools-menu
router path: 3-tool menu, `enable_thinking:false`, no tool_choice, one
corrective retry on no-usable-tool-call), same sidecar, same battery,
ROUTER_MAX_TOKENS=192. The instrument (`emission_rate.rs`) was updated to
the tools seam before this run. Numbers re-confirmed at the final branch
HEAD (after the over-quote coercion fix) — identical counts.

Buckets: `clean` = first-shot usable tool call, untruncated; `degraded` =
decided but from a length-truncated reply; `retried` = decided on the
corrective retry; `undecided` = no usable tool call twice; `unavailable` =
transport failure.

| group       | clean | degraded | retried | undecided | unavailable |
|-------------|-------|----------|---------|-----------|-------------|
| northlight  | 30/30 | 0        | 0       | 0         | 0           |
| chat        | 15/15 | 0        | 0       | 0         | 0           |
| total       | 45/45 | 0        | 0       | 0         | 0           |

Run took ~191 s (~4.2 s/call — the tool envelope renders the menu into
every request, slightly slower per call than the prompt-JSON seam's
~3.9 s).

Bucket-semantics note: since 7b0254a the `retried` bucket also admits
omitted-`lang` retries — a usable tool call missing only its language
tag gets its own corrective retry, and a failed or unusable retry still
lands `retried` (the first decision proceeds in English). Numbers
recorded before that change measured only unusable-call retries and are
not comparable.

## Reading

On this fixed battery at temperature 0, both seams emit 45/45 clean —
the battery cannot separate them on emission rate alone (it was chosen
for decision-quality eval, not for malformed-emission stress). What the
tools seam buys here is structural: the `finish_reason:"tool_calls"`
signal replaces hoping the reply is JSON, argument quirks are absorbed
by coercion instead of depending on the model's JSON discipline, and
the two residual failure classes now have honest bounded handling (one
corrective retry; unavailability without retry) where the prompt-JSON
path silently degraded to a keyword search. The honest-outcome paths
(retried / undecided / unavailable) fired zero times on this battery.

Livecheck note: the six-check live regression plus greeting and
unknown-person all pass through the tools seam (answer drift reported,
no invariant regressions vs baseline).

