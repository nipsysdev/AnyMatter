# Sectioned-selection stress battery (story #116)

Instrument: `src-tauri/src/ask/pick_stress.rs` — `#[ignore]`d live test
(`PICK_STRESS_SIDECAR_CMD=... cargo test --lib pick_stress_run -- --ignored --nocapture`
from `src-tauri/`). Synthetic sender rows (fixed-seed, example.* domains, zero real
PII) in sections of 40 under two numbering schemes; the model replies with
row numbers; a pure validator classifies them. 3 repeats per cell, temperature 0,
`enable_thinking:false`, one call per section per repeat. Failure replies are pinned as
fixtures under `src-tauri/src/ask/pick-fixtures/` and replayed by a unit test.

Run: model `mlx-community/Qwen3.5-4B-4bit`.

| cell | calls | parse-rate | invented | dup | garbage | irrelevant | omission | precision | recall | mean ms | p95 ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| s30-per-low | 3 | 1.00 | 0 | 0 | 0 | 0 | 0.00 | 1.00 | 1.00 | 2664 | 2739 |
| s30-per-high | 3 | 1.00 | 0 | 0 | 0 | 0 | 0.03 | 1.00 | 0.97 | 3327 | 3383 |
| s30-global-low | 3 | 1.00 | 0 | 0 | 0 | 0 | 0.00 | 1.00 | 1.00 | 2720 | 2760 |
| s30-global-high | 3 | 1.00 | 0 | 0 | 0 | 0 | 0.00 | 1.00 | 1.00 | 3330 | 3362 |
| s100-per-low | 9 | 1.00 | 0 | 0 | 0 | 8 | 0.00 | 0.53 | 1.00 | 2760 | 3410 |
| s100-per-high | 9 | 1.00 | 0 | 0 | 0 | 1 | 0.03 | 0.97 | 0.97 | 2848 | 3490 |
| s100-global-low | 9 | 1.00 | 0 | 0 | 0 | 5 | 0.00 | 0.64 | 1.00 | 2718 | 3257 |
| s100-global-high | 9 | 1.00 | 0 | 0 | 0 | 1 | 0.03 | 0.97 | 0.97 | 2994 | 4151 |
| s300-per-low | 24 | 1.00 | 0 | 0 | 0 | 31 | 0.00 | 0.23 | 1.00 | 3229 | 4119 |
| s300-per-high | 24 | 1.00 | 0 | 0 | 0 | 18 | 0.00 | 0.67 | 1.00 | 3307 | 3935 |
| s300-global-low | 24 | 1.00 | 0 | 0 | 0 | 121 | 0.00 | 0.07 | 1.00 | 3741 | 5033 |
| s300-global-high | 24 | 1.00 | 0 | 0 | 0 | 24 | 0.00 | 0.60 | 1.00 | 3525 | 4237 |
| s100-per-low-rev | 9 | 1.00 | 0 | 0 | 0 | 4 | 0.00 | 0.69 | 1.00 | 2882 | 3611 |

Position histograms (position within section → times picked) and full
per-cell JSON live in `PICK-STRESS.json` beside this file.
## Relevance-verification battery

Instrument: `src-tauri/src/ask/pick_stress/relevance.rs` — phase-2 live test
(`PICK_STRESS_SIDECAR_CMD=... cargo test --lib pick_stress_relevance_run -- --ignored
--nocapture` from `src-tauri/`). The sparse phase-1 cells (per-section numbering)
plus one French-criterion cell, 3 repeats each: the pinned selection call runs
per section, then EVERY picked row gets one fused verdict call — strict relevance
judgment plus one descriptive line (no dates, no numbers), temperature 0,
`enable_thinking:false`, one corrective retry, fail-closed, digit-fenced line.
Pass bar per cell: precision-after ≥ 0.80 AND recall-after ≥ 0.95.

Run: model `mlx-community/Qwen3.5-4B-4bit`.

| cell | lang | picks | kept | precision before | precision after | recall after | verdict |
|---|---|---|---|---|---|---|---|
| s30-per-low | EN | 9 | 9 | 1.00 | 1.00 | 1.00 | PASS |
| s100-per-low | EN | 17 | 9 | 0.53 | 1.00 | 1.00 | PASS |
| s300-per-low | EN | 40 | 9 | 0.23 | 1.00 | 1.00 | PASS |
| s300-per-high | EN | 54 | 36 | 0.67 | 1.00 | 1.00 | PASS |
| s30-per-low-fr | FR | 9 | 9 | 1.00 | 1.00 | 1.00 | PASS |

One-liner health per cell:

| cell | calls | parsed 1st | retry-recovered | fail-closed | transport | fence | empty line | rungs S/L/R | mean ms | p95 ms |
|---|---|---|---|---|---|---|---|---|---|---|
| s30-per-low | 9 | 9 | 0 | 0 | 0 | 0 | 0 | 9/0/0 | 1198 | 1310 |
| s100-per-low | 17 | 17 | 0 | 0 | 0 | 0 | 0 | 17/0/0 | 1062 | 1271 |
| s300-per-low | 40 | 40 | 0 | 0 | 0 | 0 | 0 | 40/0/0 | 975 | 1206 |
| s300-per-high | 54 | 54 | 0 | 0 | 0 | 0 | 0 | 54/0/0 | 1114 | 1286 |
| s30-per-low-fr | 9 | 9 | 0 | 0 | 0 | 0 | 0 | 9/0/0 | 1198 | 1313 |

### Wrongly dropped true picks

None — every true pick survived the fused check.

### FR language pin (s30-per-low-fr)

Verdict accuracy is the cell's precision/recall row above. Lines in French: 9/9 (1.00) → PASS.
