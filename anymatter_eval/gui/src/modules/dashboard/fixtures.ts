import type { ReportDoc, RunsDoc, TrendDoc } from "../engine/types";

// Small, shape-true engine fixtures (docs.rs field sets) for RTL
// tests: three graded runs of one scenario with an inbox-version
// change before the newest run.
export const runsFixture: RunsDoc = {
  schema_version: 1,
  runs: [
    {
      id: "north-20261002T000000Z-abc1234",
      created: "2026-10-02T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_464_000,
      world_hash: "9a8b7c",
      manifest_sha256: "a".repeat(64),
    },
  ],
  unreadable: [],
};

export const trendFixture: TrendDoc = {
  schema_version: 1,
  scenario: "northlight-machine",
  last: 20,
  basis: "mean-of-ok-repeats",
  points: [
    {
      run_id: "north-1",
      created: "2026-09-20T00:00:00Z",
      world_hash: "111aaa",
      scores: {
        classification: 0.95,
        threading: 0.7,
        matters: 0.78,
        extraction: 0.6,
        resolution: 0.66,
        ask: 0.4,
        trust: 2,
      },
    },
    {
      run_id: "north-2",
      created: "2026-09-25T00:00:00Z",
      world_hash: "111aaa",
      scores: {
        classification: 0.96,
        threading: 0.71,
        matters: 0.78,
        extraction: 0.62,
        resolution: 0.66,
        ask: 0.4,
        trust: 2,
      },
    },
    {
      run_id: "north-3",
      created: "2026-10-02T00:00:00Z",
      world_hash: "9a8b7c",
      scores: {
        classification: 0.97,
        threading: 0.72,
        matters: 0.79,
        extraction: 0.72,
        resolution: 0.67,
        ask: 0.3,
        trust: 1,
      },
    },
  ],
  skipped: [],
};

export const reportFixture: ReportDoc = {
  schema_version: 1,
  run: {
    id: "north-20261002T000000Z-abc1234",
    created: "2026-10-02T00:00:00Z",
    scenario: "northlight-machine",
    world_hash: "9a8b7c",
    manifest_sha256: "a".repeat(64),
    git_hash: "abc1234",
    model_mode: "sidecar",
    model_acquisition: "door-adopted",
    duration_ms: 4_464_000,
    repeats_scored: 3,
    repeats_skipped: 0,
  },
  dimensions: [
    { key: "classification", label: "Email Classification", score: 0.97, per_repeat: [0.97, 0.96, 0.98] },
    { key: "threading", label: "Thread Grouping", score: 0.72, per_repeat: [0.72, 0.71, 0.73] },
    { key: "matters", label: "Matter Detection", score: 0.79, per_repeat: [0.79, 0.78, 0.8] },
    { key: "extraction", label: "Entity Extraction", score: 0.72, per_repeat: [0.72, 0.7, 0.74] },
    { key: "resolution", label: "Entity Resolution", score: 0.67, per_repeat: [0.67, 0.66, 0.68] },
    { key: "ask", label: "Ask Answers", score: 0.3, per_repeat: [0.3, 0.3, 0.3] },
    { key: "trust", label: "Never invents", score: 1, per_repeat: [1, 1, 1] },
  ],
  questions: [
    { qid: "Q01", per_repeat_verdicts: ["correct", "correct", "correct"], cause: "count-form" },
    { qid: "Q02", per_repeat_verdicts: ["incorrect", "recorded", "incorrect"], cause: "no-path-outcome" },
  ],
  coverage: { strict: 4, strict_correct: 3, recorded: 5, no_path: 1, no_match_literal: 0, total: 10 },
  trust: { trap_inventions: 0, missed_refusals: 1, false_merges: 0 },
  oracle: { pass: true, baseline: { singletons_ami: 0.12, one_cluster_ari: 0 } },
};
