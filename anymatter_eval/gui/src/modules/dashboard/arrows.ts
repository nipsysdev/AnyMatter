// Pure dashboard math: movement arrows (the newest run's score
// against the mean of the runs before it — same corpus vintage only,
// so a corpus boundary resets the arrows), the verdict sentence,
// vintage markers, and the window span label. No I/O — unit-tested
// directly against trend fixtures.

import type { TrendDoc, TrendPointDoc } from "../engine/types";
import { LOWER_IS_BETTER_KEYS } from "../engine/types";

// Fraction scores step by question granularity; the count-scale trust
// score needs a proportionally wider band to read integer deltas as
// signal rather than jitter.
const STEADY_BAND = 0.01;
const COUNT_SCALE_STEADY_BAND = 0.5;

export type MovementWord = "improving" | "steady" | "slipping";

export interface Movement {
  key: string;
  delta: number | null;
  word: MovementWord | null;
}

/// One dimension's movement across the trend window: the newest
/// score against the mean of every prior score. No arrow when fewer
/// than two points exist, or when the NEWEST point lacks the
/// dimension (an older score must never pose as current).
export function movementOf(points: TrendPointDoc[], key: string): Movement {
  const latestPoint = points[points.length - 1];
  if (!latestPoint || typeof latestPoint.scores[key] !== "number") {
    return { key, delta: null, word: null };
  }
  const scores = points
    .map((point) => point.scores[key])
    .filter((score): score is number => typeof score === "number");
  if (scores.length < 2) {
    return { key, delta: null, word: null };
  }
  const latestScore = scores[scores.length - 1];
  if (latestScore === undefined) {
    return { key, delta: null, word: null };
  }
  const priorMean =
    scores.slice(0, -1).reduce((sum, score) => sum + score, 0) /
    (scores.length - 1);
  const delta = latestScore - priorMean;
  const lowerIsBetter = LOWER_IS_BETTER_KEYS.has(key);
  const band = lowerIsBetter ? COUNT_SCALE_STEADY_BAND : STEADY_BAND;
  const improved = lowerIsBetter ? delta < -band : delta > band;
  const slipped = lowerIsBetter ? delta > band : delta < -band;
  let word: MovementWord = "steady";
  if (improved) {
    word = "improving";
  } else if (slipped) {
    word = "slipping";
  }
  return { key, delta, word };
}

export function movementsOf(points: TrendPointDoc[], keys: readonly string[]): Movement[] {
  return keys.map((key) => movementOf(sameVintageTail(points), key));
}

function vintageOf(point: TrendPointDoc): number | null {
  return point.corpus_vintage ?? null;
}

/// The trend window split into consecutive runs of one corpus
/// generation (None = the shared legacy bucket of pre-vintage runs).
/// A corpus boundary between buckets starts a new bucket — movement
/// math never reads across one.
function vintageBuckets(points: TrendPointDoc[]): TrendPointDoc[][] {
  const buckets: TrendPointDoc[][] = [];
  for (const point of points) {
    const bucket = buckets[buckets.length - 1];
    const head = bucket?.[0];
    if (bucket && head && vintageOf(head) === vintageOf(point)) {
      bucket.push(point);
    } else {
      buckets.push([point]);
    }
  }
  return buckets;
}

/// The bucket holding the window's newest run: arrows describe the
/// newest corpus generation only, so a vintage boundary resets them
/// to empty until same-vintage runs refill.
function sameVintageTail(points: TrendPointDoc[]): TrendPointDoc[] {
  const buckets = vintageBuckets(points);
  return buckets[buckets.length - 1] ?? [];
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
  let overall: MovementWord = "steady";
  if (slipped > improved) {
    overall = "slipping";
  } else if (improved > 0 && slipped === 0) {
    overall = "improving";
  }
  const named = slipping.length ? `: ${slipping.join(", ")}` : "";
  return `Overall: ${overall} — ${String(improved)} improving · ${String(steady)} steady · ${String(slipped)} slipping${named}`;
}

export interface VintageMarker {
  /// Index into the trend points where the inbox version changed.
  atIndex: number;
  /// Short world-hash stamp for the label.
  stamp: string;
  /// The corpus generation of the run at the boundary — the value the
  /// movement math buckets by. Null on pre-vintage runs.
  vintage: number | null;
}

/// A marker wherever the inbox version (world hash) changed between
/// consecutive points — comparisons across one are flagged, never
/// silently blended.
export function vintageMarkers(points: TrendPointDoc[]): VintageMarker[] {
  const markers: VintageMarker[] = [];
  for (let i = 1; i < points.length; i++) {
    const current = points[i];
    const previous = points[i - 1];
    if (!current || !previous) continue;
    if (current.world_hash !== previous.world_hash) {
      markers.push({
        atIndex: i,
        stamp: current.world_hash.slice(0, 6),
        vintage: current.corpus_vintage ?? null,
      });
    }
  }
  return markers;
}

/// The boundary marker's label: the inbox stamp plus the corpus
/// generation that arrows reset on — pre-vintage runs name the inbox
/// alone.
export function markerLabel(marker: VintageMarker): string {
  const vintage =
    marker.vintage === null ? "" : ` · vintage ${String(marker.vintage)}`;
  return `inbox ${marker.stamp}${vintage}`;
}

/// "last 20 runs on this inbox · Aug 28 → Oct 3" — the run-count
/// window with its covered span; runs the engine skipped (an inbox
/// change between them and now, mostly) are named, never hidden.
export function spanLabel(trend: TrendDoc): string {
  const { points } = trend;
  const firstPoint = points[0];
  const lastPoint = points[points.length - 1];
  if (!firstPoint || !lastPoint) return "no runs";
  const first = shortDate(firstPoint.created);
  const last = shortDate(lastPoint.created);
  const span = first === last ? first : `${first} → ${last}`;
  const skipped = trend.skipped.length
    ? ` · ${String(trend.skipped.length)} earlier runs not comparable`
    : "";
  return `last ${String(points.length)} runs on this inbox · ${span}${skipped}`;
}

function shortDate(created: string): string {
  const date = new Date(created);
  if (Number.isNaN(date.getTime())) return created;
  return date.toLocaleDateString("en-CA", {
    month: "short",
    day: "numeric",
  });
}
