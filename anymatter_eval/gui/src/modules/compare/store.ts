import { atom } from "nanostores";
import { readRuns } from "../engine/client";
import type { RunsDoc } from "../engine/types";

export interface CompareRunsReady {
  status: "ready";
  runs: RunsDoc;
}

export type CompareRunsState =
  | { status: "loading" }
  | CompareRunsReady
  | { status: "error"; message: string };

export const $compareRuns = atom<CompareRunsState>({ status: "loading" });

export async function loadCompareRuns() {
  try {
    const runs = await readRuns();
    $compareRuns.set({ status: "ready", runs });
  } catch (error) {
    $compareRuns.set({
      status: "error",
      message: error instanceof Error ? error.message : String(error),
    });
  }
}
