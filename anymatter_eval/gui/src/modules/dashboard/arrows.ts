// Pure dashboard math: movement arrows (last run vs the average of
// the runs before it, per the locked 2026-10-03 semantics), the
// verdict sentence, vintage markers, and the window span label. No
// I/O — unit-tested directly against trend fixtures.

import type { TrendDoc, TrendPointDoc } from "../engine/types";
import { LOWER_IS_BETTER_KEYS } from "../engine/types";

// Inside this band a delta reads as noise, not movement.
const STEADY_BAND = 0.01;

export type MovementWord = "improving" | "steady" | "slipping";

export interface Movement {
  key: string;
  delta: number | null;
  word: MovementWord | null;
}

/// One dimension's movement across the trend window: the newest
/// score against the mean of every prior score. Fewer than two
/// points means no arrow yet (first-run state).
export function movementOf(points: TrendPointDoc[], key: string): Movement {
  const scores = points
    .map((point) => point.scores[key])
    .filter((score): score is number => typeof score === "number");
  const latest = scores.length ? scores[scores.length - 1] : null;
  if (scores.length < 2 || latest === null) {
    return { key, delta: null, word: null };
  }
  const priorMean =
    scores.slice(0, -1).reduce((sum, score) => sum + score, 0) /
    (scores.length - 1);
  const delta = latest - priorMean;
  const lowerIsBetter = LOWER_IS_BETTER_KEYS.has(key);
  const improved = lowerIsBetter ? delta < -STEADY_BAND : delta > STEADY_BAND;
  const slipped = lowerIsBetter ? delta > STEADY_BAND : delta < -STEADY_BAND;
  return {
    key,
    delta,
    word: improved ? "improving" : slipped ? "slipping" : "steady",
  };
}

export function movementsOf(points: TrendPointDoc[], keys: readonly string[]): Movement[] {
  return keys.map((key) => movementOf(points, key));
}

/// The top-strip sentence: counts per word, naming every slipping
/// capability. Suppressed (null) until arrows exist.
export function verdictSentence(
  entries: { label: string; word: MovementWord | null }[],
): string | null {
  if (!entries.some((entry) => entry.word !== null)) return null;
  const count = (word: MovementWord) =>
    entries.filter((entry) => entry.word === word).length;
  const improved = count("improving");
  const steady = count("steady");
  const slipped = count("slipping");
  const slipping = entries
    .filter((entry) => entry.word === "slipping")
    .map((entry) => entry.label);
  const overall =
    slipped > improved ? "slipping" : improved > 0 && slipped === 0 ? "improving" : "steady";
  const named = slipping.length ? `: ${slipping.join(", ")}` : "";
  return `Overall: ${overall} — ${improved} improving · ${steady} steady · ${slipped} slipping${named}`;
}

export interface VintageMarker {
  /// Index into the trend points where the inbox version changed.
  atIndex: number;
  /// Short world-hash stamp for the label.
  stamp: string;
}

/// A marker wherever the inbox version (world hash) changed between
/// consecutive points — comparisons across one are flagged, never
/// silently blended.
export function vintageMarkers(points: TrendPointDoc[]): VintageMarker[] {
  const markers: VintageMarker[] = [];
  for (let i = 1; i < points.length; i++) {
    if (points[i].world_hash !== points[i - 1].world_hash) {
      markers.push({ atIndex: i, stamp: points[i].world_hash.slice(0, 6) });
    }
  }
  return markers;
}

/// "last 20 runs · Aug 28 → Oct 3" — the run-count window with its
/// covered time span written out.
export function spanLabel(trend: TrendDoc): string {
  const { points } = trend;
  if (!points.length) return "no runs";
  const first = shortDate(points[0].created);
  const last = shortDate(points[points.length - 1].created);
  return `last ${points.length} runs · ${first} → ${last}`;
}

function shortDate(created: string): string {
  const date = new Date(created);
  if (Number.isNaN(date.getTime())) return created;
  return date.toLocaleDateString("en-CA", {
    month: "short",
    day: "numeric",
  });
}
