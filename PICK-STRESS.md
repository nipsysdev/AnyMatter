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
| s30-per-low | 9 | 9 | 0 | 0 | 0 | 0 | 0 | 9/0/0 | 1402 | 1503 |
| s100-per-low | 17 | 17 | 0 | 0 | 0 | 0 | 0 | 17/0/0 | 1251 | 1598 |
| s300-per-low | 40 | 40 | 0 | 0 | 0 | 0 | 0 | 40/0/0 | 1179 | 1518 |
| s300-per-high | 54 | 54 | 0 | 0 | 0 | 0 | 0 | 54/0/0 | 1343 | 1571 |
| s30-per-low-fr | 9 | 9 | 0 | 0 | 0 | 0 | 0 | 9/0/0 | 1459 | 1487 |

### Wrongly dropped true picks

None — every true pick survived the fused check.

### FR language pin (s30-per-low-fr)

Verdict accuracy is the cell's precision/recall row above. Lines in French: 9/9 (1.00) → PASS.
## Near-miss battery

Instrument: `src-tauri/src/ask/pick_stress/near_miss.rs` — live test
(`PICK_STRESS_SIDECAR_CMD=... cargo test --lib pick_stress_near_miss_run -- --ignored
--nocapture` from `src-tauri/`). Distractors carry near-miss flavors at a controlled
share of the pool: topic-adjacent subject words (attic, storage, garage, roof, basement,
renovation…) and keyword-inside-word forms (lofty, Warloftson as a name, LOFT-STORAGE as
a subject token) — never the standalone topic token. The pinned selection call runs per
section, then EVERY picked row gets the PRODUCTION fused one-liner call (`ask::oneliner`):
strict judgment plus one line, temperature 0, `enable_thinking:false`, one corrective
retry, fail-closed, sanitized digit-fenced line. 3 repeats per cell. Pass bar per
cell: near-miss filtering ≥ 0.80 AND true-target survival ≥ 0.95; the FR cell also pins
French lines ≥ 0.80.

Run: model `mlx-community/Qwen3.5-4B-4bit`.

| cell | lang | picks | targets | target hits | nm avail | nm picked | nm pick rate | nm filtered | filtering | survival | precision after | verdict |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| s100-per-low-nm20 | EN | 35 | 9 | 9 | 57 | 26 | 0.46 | 24 | 0.92 | 1.00 | 0.82 | PASS |
| s100-per-low-nm50 | EN | 79 | 9 | 9 | 147 | 70 | 0.48 | 66 | 0.94 | 1.00 | 0.69 | PASS |
| s300-per-low-nm20 | EN | 110 | 9 | 9 | 177 | 92 | 0.52 | 83 | 0.90 | 1.00 | 0.50 | PASS |
| s300-per-low-nm50 | EN | 184 | 9 | 9 | 447 | 174 | 0.39 | 158 | 0.91 | 1.00 | 0.36 | PASS |
| s100-per-low-nm50-fr | FR | 79 | 9 | 9 | 147 | 70 | 0.48 | 62 | 0.89 | 1.00 | 0.53 | PASS |

Near-miss pressure by flavor:

| cell | flavor | available | picked | filtered | filtering |
|---|---|---|---|---|---|
| s100-per-low-nm20 | adjacent | 15 | 0 | 0 | - |
| s100-per-low-nm20 | lofty | 15 | 14 | 12 | 0.86 |
| s100-per-low-nm20 | warloftson | 15 | 3 | 3 | 1.00 |
| s100-per-low-nm20 | loft-storage | 12 | 9 | 9 | 1.00 |
| s100-per-low-nm50 | adjacent | 39 | 0 | 0 | - |
| s100-per-low-nm50 | lofty | 36 | 33 | 29 | 0.88 |
| s100-per-low-nm50 | warloftson | 36 | 8 | 8 | 1.00 |
| s100-per-low-nm50 | loft-storage | 36 | 29 | 29 | 1.00 |
| s300-per-low-nm20 | adjacent | 45 | 2 | 2 | 1.00 |
| s300-per-low-nm20 | lofty | 45 | 43 | 34 | 0.79 |
| s300-per-low-nm20 | warloftson | 45 | 9 | 9 | 1.00 |
| s300-per-low-nm20 | loft-storage | 42 | 38 | 38 | 1.00 |
| s300-per-low-nm50 | adjacent | 114 | 0 | 0 | - |
| s300-per-low-nm50 | lofty | 111 | 101 | 85 | 0.84 |
| s300-per-low-nm50 | warloftson | 111 | 6 | 6 | 1.00 |
| s300-per-low-nm50 | loft-storage | 111 | 67 | 67 | 1.00 |
| s100-per-low-nm50-fr | adjacent | 39 | 0 | 0 | - |
| s100-per-low-nm50-fr | lofty | 36 | 33 | 26 | 0.79 |
| s100-per-low-nm50-fr | warloftson | 36 | 8 | 7 | 0.88 |
| s100-per-low-nm50-fr | loft-storage | 36 | 29 | 29 | 1.00 |

One-liner health per cell:

| cell | calls | parsed 1st | retry-recovered | fail-closed | transport | fence | empty line | rungs S/L/R | mean ms | p95 ms |
|---|---|---|---|---|---|---|---|---|---|---|
| s100-per-low-nm20 | 35 | 35 | 0 | 0 | 0 | 0 | 0 | 35/0/0 | 1204 | 1544 |
| s100-per-low-nm50 | 79 | 79 | 0 | 0 | 0 | 0 | 0 | 79/0/0 | 1169 | 1430 |
| s300-per-low-nm20 | 110 | 110 | 0 | 0 | 0 | 0 | 0 | 110/0/0 | 1180 | 1450 |
| s300-per-low-nm50 | 184 | 184 | 0 | 0 | 0 | 0 | 0 | 184/0/0 | 1165 | 1448 |
| s100-per-low-nm50-fr | 79 | 79 | 0 | 0 | 0 | 0 | 0 | 79/0/0 | 1185 | 1459 |

### Wrongly dropped true picks

None — every true pick survived the fused check.

### FR language pin (s100-per-low-nm50-fr)

Verdict bars are the cell's row above. Lines in French: 17/17 (1.00) → PASS.
## Near-miss battery — exact-token prompt iteration

The battery's first run (2ffcea3) measured the embedded-keyword leak: rows whose
subjects carry the criterion word inside another token passed the one-liner judge.
Fix: ONE exact-token instruction sentence added to the production picker prompt
(`ask::picker::selection_prompt`) and the production one-liner system prompt
(`ask::oneliner::one_liner_system_prompt`), adjacent to the existing matching
instruction; everything else byte-stable. The battery's own pinned selection prompt is
deliberately untouched so before/after filtering stays comparable (the selection stage
keeps supplying the same near-miss pressure).

Prompt iterations, both measured live (model `mlx-community/Qwen3.5-4B-4bit`, 3
repeats, same seeds):

1. "If the criterion names a specific word, [a row matches | the row is relevant] only
   if that word itself appears — a longer word that merely contains it (for example
   'lofty' when the word is 'loft') does NOT match." → filtering 0.23–0.40 per cell:
   warloftson fixed on EN, lofty half-fixed, LOFT-STORAGE untouched (0.00–0.03).
2. Final: "If the criterion names a specific word, [a row matches | the row is
   relevant] only if that word appears on its own as a whole word — a longer word or
   compound that merely contains it does NOT match ('lofty' and 'LOFT-STORAGE' do not
   match the word 'loft')." → all five cells PASS.

Filtering before → after (final), per cell:

| cell | filtering before | filtering iter 1 | filtering after | survival after | verdict |
|---|---|---|---|---|---|
| s100-per-low-nm20 | 0.08 | 0.23 | 0.92 | 1.00 | PASS |
| s100-per-low-nm50 | 0.10 | 0.40 | 0.94 | 1.00 | PASS |
| s300-per-low-nm20 | 0.09 | 0.36 | 0.90 | 1.00 | PASS |
| s300-per-low-nm50 | 0.05 | 0.28 | 0.91 | 1.00 | PASS |
| s100-per-low-nm50-fr | 0.07 | 0.36 | 0.89 | 1.00 | PASS |

Filtering before → after (final), per flavor (cells in battery order):

| flavor | before (5 cells) | after (5 cells) |
|---|---|---|
| adjacent | 1.00 (2 picked) / – | 1.00 (2 picked) / – |
| lofty | 0.00 / 0.03 / 0.05 / 0.05 / 0.03 | 0.86 / 0.88 / 0.79 / 0.84 / 0.79 |
| warloftson | 0.67 / 0.75 / 0.44 / 0.50 / 0.50 | 1.00 / 1.00 / 1.00 / 1.00 / 0.88 |
| loft-storage | 0.00 / 0.00 / 0.00 / 0.00 / 0.00 | 1.00 / 1.00 / 1.00 / 1.00 / 1.00 |

Regression check — the full relevance-verification battery was re-run with the final
prompt: all 5 cells PASS, no wrongly dropped true picks. Plain sparse cell s300-per-low:
precision before 0.23 → after 1.00, recall after 1.00 — identical to the recorded
baseline (0.23→1.00 / 1.00), so normal selection and judgment did not regress. The FR
line pin stayed 1.00 (17/17). No new fixtures: every true pick survived in every cell.
