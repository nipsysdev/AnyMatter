import { atom } from "nanostores";
import { readRuns, readScenarios } from "../engine/client";
import type { RunsDoc, ScenariosDoc } from "../engine/types";

export interface LaunchReady {
  status: "ready";
  scenarios: ScenariosDoc;
  runs: RunsDoc;
}

export type LaunchState =
  | { status: "loading" }
  | LaunchReady
  | { status: "error"; message: string };

export const $launchData = atom<LaunchState>({ status: "loading" });

export async function loadLaunch() {
  $launchData.set({ status: "loading" });
  try {
    const [scenarios, runs] = await Promise.all([readScenarios(), readRuns()]);
    $launchData.set({ status: "ready", scenarios, runs });
  } catch (error) {
    $launchData.set({
      status: "error",
      message: error instanceof Error ? error.message : String(error),
    });
  }
}
