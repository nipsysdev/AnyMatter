import type { QuestionDoc, ReportDoc, RunSummaryDoc, RunsDoc } from "../engine/types";
import { reportFixture } from "../dashboard/fixtures";

// Shape-true engine fixtures (docs.rs field sets) for the runs views:
// a short newest-first history, a longer one for pagination, and a
// report with per-question detail plus an older record without it.
export function makeRun(
  overrides: Partial<RunSummaryDoc> & Pick<RunSummaryDoc, "id" | "created">,
): RunSummaryDoc {
  return {
    scenario: "northlight-machine",
    repeats_ok: 3,
    repeats_failed: 0,
    graded: true,
    duration_ms: 4_464_000,
    world_hash: "9a8b7c",
    manifest_sha256: "a".repeat(64),
    ...overrides,
  };
}

export const runsListFixture: RunsDoc = {
  schema_version: 1,
  runs: [
    makeRun({
      id: "north-20261002T120000Z-run1",
      created: "2026-10-02T12:00:00Z",
      repeats_ok: 2,
      repeats_failed: 1,
      duration_ms: 4_464_000,
    }),
    makeRun({
      id: "north-20261001T120000Z-run0",
      created: "2026-10-01T12:00:00Z",
      graded: false,
      duration_ms: null,
      world_hash: "111aaa",
    }),
  ],
  unreadable: [],
};

export function historyRunsFixture(count: number): RunsDoc {
  const newest = Date.UTC(2026, 9, 2, 12, 0, 0);
  const runs = Array.from({ length: count }, (_, index) =>
    makeRun({
      id: `north-${String(index).padStart(2, "0")}`,
      created: new Date(newest - index * 3_600_000).toISOString(),
    }),
  );
  return { schema_version: 1, runs, unreadable: [] };
}

export const detailQuestions: QuestionDoc[] = [
  {
    qid: "Q10",
    per_repeat_verdicts: ["correct", "incorrect", "correct"],
    cause: "value-drift",
    expected_answer: JSON.stringify({ answer: "4 invoices", sources: 2 }),
    expected_refusal: false,
    per_repeat_answers: [
      '{"answer": "4 invoices"}',
      "maybe five, hard to say",
      '{"answer": "4 invoices"}',
    ],
  },
  {
    qid: "Q11",
    per_repeat_verdicts: ["prose", "prose", "no-path"],
    cause: "prose-not-strict",
    expected_answer: JSON.stringify({ answer: "Lyon" }),
    expected_refusal: false,
    per_repeat_answers: [null, "It was probably Lyon.", null],
  },
  {
    qid: "Q01",
    per_repeat_verdicts: ["correct", "correct", "correct"],
    cause: "count-form",
    expected_answer: JSON.stringify({ answer: "3" }),
    per_repeat_answers: ["3", "3", "3"],
  },
];

export const reportDetailFixture: ReportDoc = {
  ...reportFixture,
  run: { ...reportFixture.run, id: "north-20261002T120000Z-run1" },
  questions: detailQuestions,
};

export const reportLegacyFixture: ReportDoc = {
  ...reportDetailFixture,
  questions: [
    { qid: "Q20", per_repeat_verdicts: ["correct", "correct"], cause: "count-form" },
  ],
};
