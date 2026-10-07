// The readiness gate: pure math over scores, bars, and the trend
// window. A capability is prod-ready at or above its bar; it reads
// "regressed" when it held the bar earlier in the window and dropped
// below it now. No I/O — unit-tested directly.

import type { TrendPointDoc } from "../engine/types";
import { LOWER_IS_BETTER_KEYS } from "../engine/types";
import { PROD_READY_BARS, TRUST_VIOLATION_BAR } from "./bars";

export type GateState = "ready" | "not-yet" | "regressed";

export interface GateResult {
  state: GateState;
  /// How far below the bar (positive number) — null when ready.
  margin: number | null;
}

export function barFor(key: string): number | undefined {
  return LOWER_IS_BETTER_KEYS.has(key)
    ? TRUST_VIOLATION_BAR
    : PROD_READY_BARS[key];
}

export function gateOf(
  key: string,
  latestScore: number | null,
  windowScores: number[],
): GateResult {
  const bar = barFor(key);
  if (bar === undefined || latestScore === null) {
    return { state: "not-yet", margin: null };
  }
  const lowerIsBetter = LOWER_IS_BETTER_KEYS.has(key);
  const passes = (score: number) =>
    lowerIsBetter ? score <= bar : score >= bar;

  if (passes(latestScore)) {
    return { state: "ready", margin: null };
  }
  const heldEarlier = windowScores.some((score) => passes(score));
  return {
    state: heldEarlier ? "regressed" : "not-yet",
    margin: Math.abs(bar - latestScore),
  };
}

export interface GateEntry {
  key: string;
  label: string;
  result: GateResult;
}

/// The dashboard's destination headline: how many capabilities hold
/// their bar, naming any that regressed within the window.
export function gateHeadline(entries: GateEntry[]): string {
  const ready = entries.filter((entry) => entry.result.state === "ready");
  const regressed = entries
    .filter((entry) => entry.result.state === "regressed")
    .map((entry) => entry.label);
  const named = regressed.length ? ` — regressed: ${regressed.join(", ")}` : "";
  return `Prod-ready: ${String(ready.length)} of ${String(entries.length)} capabilities at the bar${named}`;
}

/// Latest score and the window's scores for one dimension, straight
/// from the trend points.
export function windowScoresFor(
  points: TrendPointDoc[],
  key: string,
): { latest: number | null; window: number[] } {
  const values = points
    .map((point) => point.scores[key])
    .filter((score): score is number => typeof score === "number");
  return {
    latest: values[values.length - 1] ?? null,
    window: values,
  };
}
