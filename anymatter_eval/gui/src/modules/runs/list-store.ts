import { atom } from "nanostores";
import { readRuns } from "../engine/client";
import type { RunsDoc } from "../engine/types";

export type RunsListState =
  | { status: "loading" }
  | { status: "ready"; runs: RunsDoc }
  | { status: "error"; message: string };

export const $runsList = atom<RunsListState>({ status: "loading" });

export async function loadRunsList() {
  $runsList.set({ status: "loading" });
  try {
    $runsList.set({ status: "ready", runs: await readRuns() });
  } catch (error) {
    $runsList.set({
      status: "error",
      message: error instanceof Error ? error.message : String(error),
    });
  }
}
