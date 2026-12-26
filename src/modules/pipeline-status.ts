import type { JobProgress, JobsStatus } from "./jobs/store";
import {
  estimateEta,
  formatEta,
  jobVerb,
  selectActiveJob,
  selectRunningJob,
  type ProgressSample,
} from "./jobs/eta";
import type { MlxStatus } from "./mlx/store";
import type { StoreStatus } from "./store/store";
import { formatCount } from "../lib/format";

// Shared across the header indicator, the popover, and the chat hint.
export function hasRecordedError(
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): boolean {
  if (mlx?.phase === "failed") return true;
  if (jobs?.jobs.some((job) => job.phase === "error")) return true;
  return (
    (store?.lastError !== null && store?.lastError !== undefined) ||
    (store?.lastSyncError !== null && store?.lastSyncError !== undefined)
  );
}

// The model lifecycle counts as processing until it lands on ready or
// failed — a status that has not arrived yet is still a model starting.
function isModelBusy(mlx: MlxStatus | null): boolean {
  return mlx === null || (mlx.phase !== "ready" && mlx.phase !== "failed");
}

// The one busy definition, shared by the header indicator and the
// chat panel's hint: an import in flight, or — when nothing is
// recorded as failed — a running job or a model that has not reached
// ready or failed. A recorded error is not busy: the red dot owns
// errors, so the hint stays quiet exactly when the indicator shows
// the dot.
export function isPipelineBusy(
  importing: boolean,
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): boolean {
  if (importing) return true;
  if (hasRecordedError(mlx, store, jobs)) return false;
  return selectRunningJob(jobs) !== null || isModelBusy(mlx);
}

export type PopoverStatusKind =
  | "up-to-date"
  | "starting"
  | "model-error"
  | "sync-error"
  | "progress";

export type PopoverStatus = { kind: PopoverStatusKind; text: string };

// The popover's status line. Priority matches the header indicator's
// ladder, and both narrate the same job: one selector (selectActiveJob)
// drives the popover line and the header's loader.
export function selectPopoverStatus(
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
  samples: ProgressSample[],
  nowMs: number,
): PopoverStatus {
  if (mlx === null || (mlx.phase !== "ready" && mlx.phase !== "failed")) {
    return { kind: "starting", text: "Starting..." };
  }
  if (mlx.phase === "failed") {
    return { kind: "model-error", text: "Model error" };
  }
  if (jobs?.jobs.some((job) => job.phase === "error")) {
    return { kind: "sync-error", text: "Sync error" };
  }
  if (store?.lastError !== null && store?.lastError !== undefined) {
    return { kind: "sync-error", text: "Sync error" };
  }
  if (store?.lastSyncError !== null && store?.lastSyncError !== undefined) {
    return { kind: "sync-error", text: "Sync error" };
  }
  const job = selectActiveJob(jobs);
  if (job !== null) {
    return { kind: "progress", text: progressLine(job, samples, nowMs) };
  }
  return { kind: "up-to-date", text: "Up to date" };
}

function progressLine(
  job: JobProgress,
  samples: ProgressSample[],
  nowMs: number,
): string {
  const base = `${jobVerb(job.id)} ${formatCount(job.processed)} of ${formatCount(job.total)}`;
  // No samples yet: the plain count is the honest line — there is
  // nothing to estimate from. "Estimating" only fits while samples
  // exist but are still insufficient.
  if (samples.length === 0) return base;
  const eta = estimateEta(samples, nowMs);
  if (eta.kind === "estimating") return `${base} — estimating…`;
  if (eta.kind === "stable") return `${base} — ${formatEta(eta.etaMs)}`;
  // Stalled: show the plain count rather than a frozen estimate.
  return base;
}
