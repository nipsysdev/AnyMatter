import { atom } from "nanostores";
import { readReport, readRuns, readTrend } from "../engine/client";
import type { ReportDoc, RunsDoc, TrendDoc } from "../engine/types";

// The dashboard reads the engine three ways: the run history (newest
// first), the trend window of the most-recently-run scenario, and the
// newest run's report card. State is a plain loadable — derived math
// lives in arrows.ts and runs at render.
export interface DashboardReady {
  status: "ready";
  runs: RunsDoc;
  trend: TrendDoc;
  report: ReportDoc;
}

export type DashboardState =
  | { status: "loading" }
  | { status: "empty"; recordedCount?: number }
  | DashboardReady
  | { status: "error"; message: string };

export const $dashboard = atom<DashboardState>({ status: "loading" });

export async function loadDashboard() {
  $dashboard.set({ status: "loading" });
  try {
    const runs = await readRuns();
    const newest = runs.runs.find((run) => run.graded);
    if (!newest) {
      $dashboard.set({ status: "empty", recordedCount: runs.runs.length });
      return;
    }
    const [trend, report] = await Promise.all([
      readTrend(newest.scenario),
      readReport(newest.id),
    ]);
    $dashboard.set({ status: "ready", runs, trend, report });
  } catch (error) {
    $dashboard.set({
      status: "error",
      message: error instanceof Error ? error.message : String(error),
    });
  }
}
