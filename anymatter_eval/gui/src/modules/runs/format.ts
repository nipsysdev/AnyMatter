// Display helpers shared by the runs views: friendly timestamps and
// durations, the verdict→color mapping, and the failure/flip rules.

export function whenLabel(created: string): string {
  const date = new Date(created);
  if (Number.isNaN(date.getTime())) return created;
  const day = date.toLocaleDateString("en-CA", { month: "short", day: "numeric" });
  const time = date.toLocaleTimeString("en-CA", {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
  return `${day}, ${time}`;
}

export function durationLabel(durationMs: number | null): string {
  if (durationMs === null) return "—";
  const minutes = durationMs / 60_000;
  if (minutes < 1) return "< 1 min";
  if (minutes < 90) return `${String(Math.round(minutes))} min`;
  return `${(durationMs / 3_600_000).toFixed(1)} h`;
}

export function scoreLabel(score: number): string {
  return Number.isInteger(score) ? String(score) : score.toFixed(2);
}

export function verdictClass(verdict: string): string {
  if (verdict === "correct") return "text-green-700 dark:text-green-400";
  if (verdict === "incorrect") return "text-red-700 dark:text-red-400";
  return "text-neutral-500 dark:text-neutral-400";
}

// A question fails when any repeat missed "correct"; it flips when the
// repeats disagree with each other.
export const isFailing = (verdicts: string[]): boolean =>
  verdicts.some((verdict) => verdict !== "correct");

export const isFlaky = (verdicts: string[]): boolean =>
  new Set(verdicts).size > 1;
