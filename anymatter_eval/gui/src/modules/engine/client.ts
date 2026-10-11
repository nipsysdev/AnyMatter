import { invoke } from "@tauri-apps/api/core";
import type {
  CmdOutcome,
  CompareDoc,
  ReportDoc,
  RunCard,
  RunsDoc,
  ScenariosDoc,
  TrendDoc,
} from "./types";

export async function engineEnsureBuilt(): Promise<string> {
  return invoke<string>("engine_ensure_built");
}

export async function engineCmd(args: string[]): Promise<CmdOutcome> {
  return invoke<CmdOutcome>("engine_cmd", { args });
}

// Resolves right after the spawn; run progress arrives through the
// card store, not through this call.
export async function runStart(scenario: string): Promise<void> {
  await invoke("run_start", { scenario });
}

export async function runStop(): Promise<boolean> {
  return invoke<boolean>("run_stop");
}

// The current card list — the poller only pushes changes, so a fresh
// webview reads the full state once on mount.
export async function readLiveRunCards(): Promise<RunCard[]> {
  return invoke<RunCard[]>("live_run_cards");
}

// Typed reads over the one-shot bridge: parse the engine's stdout as
// the requested doc, surfacing stderr when the command failed.
async function readDoc<T>(args: string[]): Promise<T> {
  const outcome = await engineCmd(args);
  if (outcome.exit === null || outcome.exit !== 0 || !outcome.stdout.trim()) {
    throw new Error(outcome.stderr.trim() || `engine command failed: ${args.join(" ")}`);
  }
  return JSON.parse(outcome.stdout) as T;
}

export const readScenarios = () => readDoc<ScenariosDoc>(["scenarios"]);
export const readRuns = () => readDoc<RunsDoc>(["runs"]);
export const readReport = (runId: string, questionsDetail = false) =>
  readDoc<ReportDoc>([
    "report",
    runId,
    ...(questionsDetail ? ["--questions-detail"] : []),
  ]);
export const readTrend = (scenario: string) => readDoc<TrendDoc>(["trend", scenario]);
export const readCompare = (runA: string, runB: string) =>
  readDoc<CompareDoc>(["compare", runA, runB]);
