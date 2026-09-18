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

## AFTER (tools seam)

(to be appended after implementation)
