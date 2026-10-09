import type { QuestionDoc, ReportDoc, RunsDoc } from "../engine/types";

// Newest first, as the engine lists them: north-r3 → north-r1.
export const flakyRunsFixture: RunsDoc = {
  schema_version: 1,
  runs: [
    { id: "north-r3", created: "2026-10-02T00:00:00Z", scenario: "northlight-machine", repeats_ok: 3, repeats_failed: 0, graded: true, duration_ms: 4_464_000, world_hash: "9a8b7c", manifest_sha256: "a".repeat(64) },
    { id: "north-r2", created: "2026-09-28T00:00:00Z", scenario: "northlight-machine", repeats_ok: 3, repeats_failed: 0, graded: true, duration_ms: 4_464_000, world_hash: "9a8b7c", manifest_sha256: "a".repeat(64) },
    { id: "north-r1", created: "2026-09-24T00:00:00Z", scenario: "northlight-machine", repeats_ok: 3, repeats_failed: 0, graded: true, duration_ms: 4_464_000, world_hash: "9a8b7c", manifest_sha256: "a".repeat(64) },
  ],
  unreadable: [],
};

function report(id: string, created: string, questions: QuestionDoc[]): ReportDoc {
  return {
    schema_version: 1,
    run: {
      id,
      created,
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
    dimensions: [],
    questions,
    coverage: { strict: 3, strict_correct: 3, recorded: 0, no_path: 0, no_match_literal: 0, total: 3 },
    trust: { trap_inventions: 0, missed_refusals: 0, false_merges: 0 },
    oracle: { pass: true, baseline: null },
  };
}

const correct = (qid: string): QuestionDoc => ({
  qid,
  per_repeat_verdicts: ["correct", "correct", "correct"],
  cause: "",
});

export const flakyReportR3: ReportDoc = report("north-r3", "2026-10-02T00:00:00Z", [
  correct("Q01"),
  {
    qid: "Q02",
    per_repeat_verdicts: ["correct", "incorrect", "correct"],
    cause: "",
  },
  correct("Q03"),
]);

export const flakyReportR2: ReportDoc = report("north-r2", "2026-09-28T00:00:00Z", [
  correct("Q01"),
  correct("Q02"),
  {
    qid: "Q03",
    per_repeat_verdicts: ["incorrect", "incorrect", "incorrect"],
    cause: "",
  },
]);

// north-r1 carries Q04 alone, so skipping its unreadable report is
// visible in the rendered table.
export const flakyReportR1: ReportDoc = report("north-r1", "2026-09-24T00:00:00Z", [
  correct("Q01"),
  correct("Q02"),
  correct("Q03"),
  correct("Q04"),
]);
