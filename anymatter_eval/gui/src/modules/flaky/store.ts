import { atom } from "nanostores";
import { readReport, readRuns } from "../engine/client";
import type { ReportDoc } from "../engine/types";

export const FLAKY_WINDOW = 10;

export interface FlakyRow {
  qid: string;
  runChips: string[];
  withinFlips: number;
  acrossFlips: number;
  reading: "flaky" | "moved" | "stable";
}

export interface FlakySummary {
  scenario: string;
  rows: FlakyRow[];
  skipped: number;
  windowSize: number;
}

export type FlakyState =
  | { status: "loading" }
  | { status: "empty" }
  | { status: "ready"; summary: FlakySummary }
  | { status: "error"; message: string };

export const $flaky = atom<FlakyState>({ status: "loading" });

export async function loadFlaky() {
  $flaky.set({ status: "loading" });
  try {
    const runs = await readRuns();
    const newest = runs.runs[0];
    const graded = runs.runs
      .filter((run) => run.scenario === newest?.scenario && run.graded)
      .slice(0, FLAKY_WINDOW);
    if (!newest || graded.length === 0) {
      $flaky.set({ status: "empty" });
      return;
    }
    // Plain report pulls: per-question verdicts, no --questions-detail.
    const reports: ReportDoc[] = [];
    let skipped = 0;
    for (const run of graded) {
      try {
        reports.push(await readReport(run.id));
      } catch {
        skipped += 1;
      }
    }
    $flaky.set({
      status: "ready",
      summary: summarize(reports, newest.scenario, skipped),
    });
  } catch (error) {
    $flaky.set({
      status: "error",
      message: error instanceof Error ? error.message : String(error),
    });
  }
}

export function summarize(
  reports: ReportDoc[],
  scenario: string,
  skipped: number,
): FlakySummary {
  const ordered = [...reports].sort((a, b) =>
    a.run.created.localeCompare(b.run.created),
  );
  const qids = new Set<string>();
  for (const report of ordered) {
    for (const question of report.questions) qids.add(question.qid);
  }

  const rows: FlakyRow[] = [];
  for (const qid of qids) {
    const perRun = ordered.map(
      (report) =>
        report.questions.find((question) => question.qid === qid)
          ?.per_repeat_verdicts ?? null,
    );
    const present = perRun.filter(
      (verdicts): verdicts is string[] => verdicts !== null && verdicts.length > 0,
    );
    const withinFlips = present.filter(
      (verdicts) => new Set(verdicts).size > 1,
    ).length;
    const majorities = present.map(majorityOf);
    let acrossFlips = 0;
    for (let i = 1; i < majorities.length; i++) {
      if (
        majorities[i] !== null &&
        majorities[i - 1] !== null &&
        majorities[i] !== majorities[i - 1]
      ) {
        acrossFlips += 1;
      }
    }
    let reading: FlakyRow["reading"] = "stable";
    if (withinFlips > 0) {
      reading = "flaky";
    } else if (acrossFlips > 0) {
      reading = "moved";
    }
    rows.push({
      qid,
      runChips: perRun.map((verdicts) => (verdicts ? chipOf(verdicts) : "–")),
      withinFlips,
      acrossFlips,
      reading,
    });
  }

  const rank = { flaky: 0, moved: 1, stable: 2 } as const;
  rows.sort(
    (a, b) => rank[a.reading] - rank[b.reading] || a.qid.localeCompare(b.qid),
  );
  return { scenario, rows, skipped, windowSize: ordered.length };
}

// Ties (e.g. a 1–1 split over two repeats) have no majority; the
// across-run delta then ignores that run.
function majorityOf(verdicts: string[]): string | null {
  const counts = new Map<string, number>();
  for (const verdict of verdicts) {
    counts.set(verdict, (counts.get(verdict) ?? 0) + 1);
  }
  const top = Math.max(...counts.values());
  const winners = [...counts.entries()].filter(([, count]) => count === top);
  if (winners.length !== 1) return null;
  const [winner] = winners;
  return winner?.[0] ?? null;
}

function chipOf(verdicts: string[]): string {
  return verdicts.map(verdictChip).join("");
}

export function verdictChip(verdict: string): string {
  if (verdict === "correct") return "✓";
  if (verdict === "incorrect") return "✗";
  if (verdict === "recorded") return "r";
  return "?";
}
