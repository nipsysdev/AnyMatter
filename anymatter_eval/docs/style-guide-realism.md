# Realism style guide — corpus v2 human-mail texture

Status: Source of truth for corpus v2 human-mail texture · story #112 · derives from the 2026-10-07 real-mail study (Enron n=224k interpersonal + SpamAssassin ham n=850).

This doc is the contract between the measured study and the mail generator. Corpus v2 keeps the northlight world unchanged — roster, matters, threads, story arcs, machine classes, traps, French share, query skeleton — and rewrites only human-class bodies. The realism boundary is texture-only: the distributions below are what regenerated mail must hit, and realism defects are fixed writing-side (regeneration toward these targets), never question-side or check-side. D2 exemplar packs are authored to these shapes, D3 supplies the sanctioned vocabulary, and the realism conformance checks enforce the ranges in §3 against this yardstick.

## 1. Target table

Provenance marks: **m** = measured in the study (with n); **adj** = 2026 era adjustment, direction stated; **der** = derived from measured numbers (discretization or ratio). Where the spec table and the study outputs disagree, the spec table wins; both disagreements are listed in §4.

| Metric | Measured anchor (n) | Era adjustment (2026 direction) | Target range (conformance-enforced) | Notes |
|---|---|---|---|---|
| Greeting mix | 83.8% open with nothing; of the 16.2% greeted: bare vocative 63.7%, dear 10.6%, hi 10.5%, hey 5.0% (m, Enron interpersonal n=224,402). Ours: 82% greet, "hi" top at 39% | 2001–03 bare-vocative culture runs higher than 2026 norms; 2026 personal mail leans hi/hey, dear stays rare | nothing+bare vocative 0.45–0.60; hi+hey 0.25–0.40; dear ≤0.05 (adj) | Family weights in §2 |
| Sign-off mix | 70.7% none; of the 29.3% that sign off: bare name 52.5%, thanks-family ~32%, regards 5.1% (m, n=224,402). Ours: 77% sign off | 2026 uses short closers (thanks/best/cheers) more, bare-name closers less | none+bare-name 0.55–0.70; short closers 0.30–0.45 (adj) | Spec's "71%" is the none-only rate; see §4 |
| Subject shapes | ≤2 words 21.8%; mean 4.7 words; RE: 31.6%; FW: 9.7%; empty 1.6% per spec (m, Enron full n=249,239) | Throwaway subjects and RE: semantics era-stable; keep ~1 in 5 short | empty 0.01–0.03; ≤2-word 0.15–0.25; 3–5-word 0.40–0.55; 6+-word 0.22–0.35; mean 4.2–5.2 words (der) | enron_full reports empty 3.5%; spec wins — §4 |
| Length, originals | New-content words: median 85, p25 36, p75 210, p90 515, mean 248.5 (m, n=124,430). Ours: median 57, p10–p90 33–119 | Substance length era-stable; 2026 phone-terseness lives in persona spread, not in the median | Histogram in §2 (der); originals median 70–100; ≥500-word share 0.07–0.15 | Buckets discretize the measured percentiles |
| Replies vs originals | Replies median 117 vs originals 85 (m, replies n=77,055) — replies longer; ours matches in direction (106 vs 57) | Stable | Reply/original median ratio 1.2–1.6 (der from 117/85 ≈ 1.38) | Multiplier rule in §2 |
| Messiness budget | Slang/typo markers on 6.6% of Enron mail, 13.9% of SA ham (m). Ours: 0% (typo_budget pinned 0) | No era shift; the two corpora bracket the target | Overall marker share 0.05–0.07; ≥30% of personas at exactly 0 (der mechanism) | Uneven per persona — some never |
| Per-persona voice | Per-sender median length p10=42 / median=104 / p90=307, ~7.3× spread (m, 1,339 senders ≥20 msgs); exclam 0.0–0.85 and questions 0.11–1.44 per 100 words (p10–p90, m) | Spread is a human constant; fingerprints restyled for 2026 (no emoji required) | Persona-median p90/p10 ≥4.0; ≥3 distinct punctuation fingerprints (der floor, toward 7×) | Fingerprint rates in §2 |
| Anchoring band | Member emails: 65% body-anchored + 2% descriptive-original + 23% chain-only + 10% none (m, n=200 sampled over 17,831 multi-message conversations of 126,366 threads) | Deal-number anchoring and RE: semantics era-stable | Overall member-evidence 0.65–0.88; per-matter profiles in §2; strict-count matters 1.00 via varied evidence | Ours 94% = over-anchored |
| French share | ~19% of personal mail (corpus invariant, spec law — not study-measured; calendar is institution machine mail and never counts) | n/a — unchanged | 0.17–0.21 of personal mail | Study corpora are EN; FR texture authored in D2 |
| Thread-subject law | Carried subjects verbatim 100% (m, n=110 prefixed); mid-thread rewrites 0% (m); fresh same-topic sends without RE: 29.5% (m); back-reference compensation 6% of anchor-poor, 4/66 (m) | Era-stable | Mid-thread rewrites 0; fresh same-topic 0.25–0.35 restated in body; back-ref compensation ≤0.10 | The body-side restatement law feeds D3 |

## 2. Machine-facing targets

Values here are final generator knobs, not illustrations. The Style schema's `greeting_families`/`signoff_families` are currently unweighted lists; v2 adds the weight maps below (schema extension) alongside the existing `length_histogram`/`typo_rate` fields.

EN personal-mail greeting weights (semantic buckets; sum = 1.0):

```yaml
greeting_weights:        # EN personal mail
  none: 0.41             # measured 0.84 (m), lowered (adj); realized none+vocative ran ~0.11 over the slot share, so the slot share sits lower
  bare_vocative: 0.10    # "<name>," opener; measured 0.10 (m)
  hi: 0.28               # measured 0.02 (m), raised (adj)
  hey: 0.08              # measured 0.01 (m), raised (adj)
  dear: 0.03             # measured 0.02 (m), held rare (adj)
  other: 0.10            # hello / good morning / greetings; measured 0.02 (m), raised (adj)
```

EN personal-mail sign-off weights (sum = 1.0):

```yaml
signoff_weights:         # EN personal mail
  none: 0.38             # measured 0.71 (m), lowered (adj); realized none+bare ran ~0.05 over the slot share, so the slot share sits lower
  bare_name: 0.14        # measured 0.15 (m)
  thanks: 0.25           # measured 0.09 (m), raised (adj)
  best: 0.11             # measured 0.01 (m), raised (adj)
  cheers: 0.06           # ~absent in Enron (m); 2026 informality (adj)
  regards: 0.05          # measured 0.02 (m)
  other: 0.01
```

Length histogram for originals, in the existing Style schema format ("lo-hi" inclusive word ranges → share; covers 20–700; sum = 1.0). Derived (der) so the sampled median lands ≈85 and the ≥500-word tail ≈10–12% (measured p90 = 515):

```yaml
length_histogram:
  20-45: 0.18
  45-110: 0.35   # bucket containing the 50th percentile; edges chosen so midpoint sampling (the current mechanism) lands the median inside 70–100
  110-250: 0.22
  250-500: 0.13
  500-700: 0.12
```

Buckets are sampled at their midpoint ±5 by the current `apply_style_slots` mechanism; bucket edges above are chosen so the median (which lands in the 45–110 bucket at midpoint ≈77, realized ≈73 after the voice-factor pull) and the ≥500 tail (bucket 500–700 at share 0.12) both sit inside the conformance bands with headroom for the per-persona voice multipliers.

Reply length multiplier: reply slots draw from the same histogram scaled ×1.05 — sample as an original, multiply the target by 1.05. The raw measured ratio is 117/85 ≈ 1.38, but the reply population skews toward recurring cast senders whose voice factors multiply on top of the sampled target, so the knob ships well below the raw ratio to hold the measured band. Conformance checks the median ratio (1.2–1.6), not the multiplier.

Subject-shape shares (sum = 1.0) plus reply-prefix share:

```yaml
subject_shapes:
  empty: 0.02            # spec anchor 1.6% (m-spec); enron_full 3.5% (m) — §4
  le_2_words: 0.20       # measured 0.218 (m)
  words_3_5: 0.48        # der; positions mean at 4.7 words (m)
  words_6_plus: 0.30     # der
```

Reply share (measured RE: 0.316) is thread TOPOLOGY, frozen by the texture-only realism boundary (spec §5: topology unchanged) — the corpus keeps its existing thread structure, so reply share is not a v2 knob and is excluded from v2 conformance; revisit only alongside a topology-era change.

Messiness rule: `typo_rate: 0.06` overall (email-level marker share). Mechanism: persona informality classes assigned at roster build — messy ≈20% of personas (markers land on ~25–30% of their mail), occasional ≈45% (markers on ~3–5% of their mail), never ≥30% (budget 0 always) (der; calibrated so the email-level share = 0.20×0.27 + 0.45×0.04 ≈ 0.07). The email-level marker share must land 0.05–0.07; markers are never spread uniformly across personas.

Voice-spread rule: assign per-persona length medians so p90/p10 across personas ≥4.0 (measured 7.3×, 42→307, m). Give each persona one punctuation fingerprint from ≥3 distinct classes, with per-100-word rates spanning ≈0–0.85 exclamations and ≈0.1–1.4 questions (m p10–p90).

Per-matter evidence profiles, as shares of the 61 matters (der; the study fixes the overall band, not the split):

```yaml
matter_evidence_profiles:
  fully_evidenced: 0.25  # 0.20–0.30; must include every strict-count matter
  loose: 0.55            # 0.50–0.65
  nearly_mute: 0.20      # 0.10–0.20
```

Small-matter rounding drives the overall rate: a one-member matter evidences its single member under any nonzero member rate, so the mix carries the braking — the first pass held 0.25/0.60/0.15 and landed at the band ceiling, the shipped 0.25/0.55/0.20 centers the overall member-evidence rate near 0.85.

Strict-count matters are fully evidenced through varied evidence — a name/alias mention in one member email, a thread connection in another, unmistakable content in a third — never uniform tokens or label stamps. The overall member-evidence rate (0.65–0.88) emerges from this mix; it is not set per email.

Thread-law knobs: mid-thread subject rewrite rate 0 (m: 0% of carried subjects); fresh same-topic sends 0.30 of same-topic new sends (band 0.25–0.35) restate the topic in the body instead of using RE:; anchor-poor emails compensate with back-reference phrases in ≤0.10 of cases (m: 6%) — a rare compensation, never a uniform crutch.

FR mail keeps its own family set (bonjour, merci, bien_a_vous) under the same texture laws; FR weights are authored with the D2 FR exemplars (the study corpora are English-only).

## 3. Conformance ranges

Principle: the corpus must sit inside these ranges, and the check compares against this real-mail yardstick — never against our previous corpus. A realism failure is fixed by regenerating mail toward §2, never by widening a range or exempting a check.

- Greetings (EN personal): nothing+bare_vocative 0.45–0.60; hi+hey 0.25–0.40; dear ≤0.05.
- Sign-offs (EN personal): none+bare_name 0.55–0.70; short closers (thanks/best/cheers/regards) 0.30–0.45.
- Subjects: empty 0.01–0.03; ≤2-word 0.15–0.25; 3–5-word 0.40–0.55; 6+-word 0.22–0.35; mean 4.2–5.2 words. (Reply/RE share excluded — topology-frozen in v2, see §2.)
- Lengths: each histogram bucket's sampled share within ±0.15 of its §2 weight (the existing style-bucket calibration tolerance); originals median 70–100 new-content words; ≥500-word share 0.07–0.15.
- Replies: reply-median / original-median ratio 1.2–1.6 (the ×1.05 mint multiplier undershoots the raw 1.38 on purpose — the reply population is cast-heavy and persona factors add the rest).
- Messiness: overall marker share 0.05–0.07; ≥30% of personas at exactly 0.
- Voice: persona length-median p90/p10 ≥4.0; ≥3 distinct punctuation fingerprints present.
- Anchoring: overall member-evidence 0.65–0.88; every strict-count matter at 1.00 with ≥2 distinct evidence forms; profile shares inside the §2 bands.
- French share of personal mail (calendar excluded): 0.17–0.21.
- Threads: mid-thread subject rewrites 0; fresh same-topic body-restatement 0.25–0.35; back-ref compensation ≤0.10.

## 4. Provenance

Era caveat: the Enron corpus is 2001–03 corporate plaintext culture — Outlook/PST habits, no HTML quoting, no chat-influenced terseness. The bare-vocative opener and no-signoff rates likely run higher than 2026 norms; RE: semantics, deal-number anchoring ("the <X> deal"), and body-side topic restatement look era-stable. Every target above takes direction from the data with a stated 2026 adjustment — never an era clone (spec §3, ruling 12.3).

Disagreements (spec table wins): (1) empty-subject share — spec 1.6% vs enron_full 3.5%; the 1.6% matches the 1,581-message role-diverse sample. Anchor 1.6%; the 0.01–0.03 band brackets both. (2) The spec's sign-off row "71% nothing / bare name" quotes the none-only rate (report.md: 71% none); none+bare-name measures ≈86% of all mail. The spec direction ("majority bare-name or none") governs, and the adjusted 2026 band (0.55–0.70) deliberately sits below the measured era rate.

Study artifacts: raw corpora, per-mailbox splits, and mined phrase counts live in `.study-realmail/` (gitignored, local-only). Aggregate numbers may be cited with provenance; verbatim real-email text and real names never enter the repo; phrase examples stay placeholder-anonymized ("the <X> deal", "your <note> of <date>", "per our <call>").
