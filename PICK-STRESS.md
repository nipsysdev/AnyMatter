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
