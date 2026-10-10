import type { CompareDoc, RunsDoc } from "../engine/types";

// Three graded runs of one scenario; the newest two are the default
// comparison pair, the third is a picker target.
export const compareRunsFixture: RunsDoc = {
  schema_version: 1,
  runs: [
    {
      id: "north-run-b",
      created: "2026-10-02T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_464_000,
      world_hash: "9a8b7c",
      manifest_sha256: "b".repeat(64),
    },
    {
      id: "north-run-a",
      created: "2026-09-25T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_320_000,
      world_hash: "111aaa",
      manifest_sha256: "a".repeat(64),
    },
    {
      id: "north-run-old",
      created: "2026-09-20T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 3,
      repeats_failed: 0,
      graded: true,
      duration_ms: 4_200_000,
      world_hash: "111aaa",
      manifest_sha256: "a".repeat(64),
    },
    {
      id: "north-run-draft",
      created: "2026-09-18T00:00:00Z",
      scenario: "northlight-machine",
      repeats_ok: 0,
      repeats_failed: 1,
      graded: false,
      duration_ms: 600_000,
      world_hash: "111aaa",
      manifest_sha256: "a".repeat(64),
    },
  ],
  unreadable: [],
};

// Classification hand-check: classification improved (+0.02), trust
// improved by dropping (2 → 1, lower-is-better), ask regressed,
// threading unchanged.
export const compareDocFixture: CompareDoc = {
  schema_version: 1,
  basis: "mean-of-ok-repeats",
  vintages: {
    a: { run_id: "north-run-a", world_hash: "111aaa", manifest_sha256: "a".repeat(64) },
    b: { run_id: "north-run-b", world_hash: "9a8b7c", manifest_sha256: "b".repeat(64) },
  },
  vintage_mismatch: true,
  not_honest: true,
  dimensions: [
    {
      key: "classification",
      label: "Email Classification",
      score_a: 0.95,
      score_b: 0.97,
      delta: 0.02,
      direction: "up",
      lower_is_better: false,
    },
    {
      key: "ask",
      label: "Ask Answers",
      score_a: 0.4,
      score_b: 0.3,
      delta: -0.1,
      direction: "down",
      lower_is_better: false,
    },
    {
      key: "trust",
      label: "Never invents",
      score_a: 2,
      score_b: 1,
      delta: -1,
      direction: "down",
      lower_is_better: true,
    },
    {
      key: "threading",
      label: "Thread Grouping",
      score_a: 0.72,
      score_b: 0.72,
      delta: 0,
      direction: "flat",
      lower_is_better: false,
    },
  ],
  questions_moved: [
    {
      qid: "Q02",
      verdicts_a: ["incorrect", "incorrect", "incorrect"],
      verdicts_b: ["correct", "correct", "correct"],
    },
    {
      qid: "Q05",
      verdicts_a: ["recorded", "recorded", "recorded"],
      verdicts_b: ["recorded", "correct", "recorded"],
    },
  ],
};

export const compareDocHonestFixture: CompareDoc = {
  ...compareDocFixture,
  vintage_mismatch: false,
  not_honest: false,
};
