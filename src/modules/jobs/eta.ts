import type { JobId, JobProgress, JobsStatus } from "./store";

// Honest remaining-time estimate for the header popover. The rate comes
// from a sliding window of progress samples, never from a single delta,
// and every failure mode degrades to showing the plain count instead of
// a frozen number.
export type ProgressSample = { processed: number; total: number; atMs: number };

export type EtaState =
  | { kind: "estimating" }
  | { kind: "stable"; etaMs: number }
  | { kind: "stalled" };

// No number until the job has enough momentum: at least this many
// samples spread over at least this much wall time.
export const MIN_SAMPLES = 3;
export const MIN_SPAN_MS = 5_000;
// Once this quiet gap passes with no job update, the observed rate is
// stale — fall back to the plain count.
export const STALL_AFTER_MS = 20_000;
// Only recent momentum counts: the window slides with every sample.
export const WINDOW_MS = 60_000;
export const MAX_SAMPLES = 120;

// Accumulates progress samples for the active job and keeps the window
// small. A new job id, a processed regression, or an inactive job resets
// the history — an estimate must never mix two runs.
export class EtaTracker {
  private jobId: JobId | null = null;
  private history: ProgressSample[] = [];

  observe(job: JobProgress | null, nowMs: number): void {
    const active =
      job !== null &&
      (job.phase === "running" || job.phase === "fetching_model");
    if (!active) {
      this.reset(null);
      return;
    }
    const last = this.history[this.history.length - 1];
    if (
      this.jobId !== job.id ||
      (last !== undefined && job.processed < last.processed)
    ) {
      this.reset(job.id);
    }
    this.history.push({
      processed: job.processed,
      total: job.total,
      atMs: nowMs,
    });
    this.prune(nowMs);
  }

  samples(): ProgressSample[] {
    return [...this.history];
  }

  private reset(jobId: JobId | null): void {
    this.jobId = jobId;
    this.history = [];
  }

  private prune(nowMs: number): void {
    while (this.history.length > MAX_SAMPLES) {
      this.history.shift();
    }
    for (;;) {
      const oldest = this.history[0];
      if (
        this.history.length <= 1 ||
        oldest === undefined ||
        oldest.atMs >= nowMs - WINDOW_MS
      ) {
        break;
      }
      this.history.shift();
    }
  }
}

export function estimateEta(
  samples: ProgressSample[],
  nowMs: number,
): EtaState {
  if (samples.length < MIN_SAMPLES) return { kind: "estimating" };
  const first = samples[0];
  const last = samples[samples.length - 1];
  if (first === undefined || last === undefined) {
    return { kind: "estimating" };
  }
  if (nowMs - last.atMs > STALL_AFTER_MS) return { kind: "stalled" };
  const span = last.atMs - first.atMs;
  if (span < MIN_SPAN_MS) return { kind: "estimating" };
  // Linear rate over the retained window: inherently smoothed, and a
  // window with no net progress means the rate has collapsed.
  const rate = (last.processed - first.processed) / span;
  if (rate <= 0) return { kind: "stalled" };
  const remaining = Math.max(0, last.total - last.processed);
  return { kind: "stable", etaMs: remaining / rate };
}

export function formatEta(etaMs: number): string {
  // Below this, rounding still lands on "1 minute" — speak plainly.
  if (etaMs < 45_000) return "less than a minute left";
  const totalMinutes = Math.round(etaMs / 60_000);
  if (totalMinutes < 60) {
    return `about ${String(totalMinutes)} ${totalMinutes === 1 ? "minute" : "minutes"} left`;
  }
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  if (minutes === 0) {
    return `about ${String(hours)} ${hours === 1 ? "hour" : "hours"} left`;
  }
  return `about ${String(hours)} h ${String(minutes)} min left`;
}

// The freshest job the backend is actively working, whether or not it
// has counted its work yet (the total may still be unknown).
export function selectRunningJob(status: JobsStatus | null): JobProgress | null {
  const active =
    status?.jobs.filter(
      (job) => job.phase === "running" || job.phase === "fetching_model",
    ) ?? [];
  let best: JobProgress | undefined;
  for (const job of active) {
    if (best === undefined || job.updatedAtUnixMs > best.updatedAtUnixMs) {
      best = job;
    }
  }
  return best ?? null;
}

// The job the popover narrates: the freshest runner with a known total.
// Ties keep the earlier slot (extraction first), so the pick stays
// deterministic across renders.
export function selectActiveJob(status: JobsStatus | null): JobProgress | null {
  const job = selectRunningJob(status);
  return job !== null && job.total > 0 ? job : null;
}

export function jobVerb(id: JobId): string {
  return id === "extraction_backfill" ? "Reading" : "Indexing";
}
