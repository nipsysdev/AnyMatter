import "./SourceHandle.css";
import { useEffect, useRef, useState } from "react";
import { useStore } from "@nanostores/react";
import { $accountStatus } from "../account/store";
import type { AccountStatus } from "../account/ipc";
import { $jobs, type JobsStatus } from "../jobs/store";
import {
  EtaTracker,
  estimateEta,
  formatEta,
  jobVerb,
  selectActiveJob,
  type ProgressSample,
} from "../jobs/eta";
import { $mlxStatus, type MlxStatus } from "../mlx/store";
import { $storeStatus, type StoreStatus } from "../store/store";
import { formatCount, percent } from "../../lib/format";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";

export type HandleState = { label: string; trailing: string | null };

const SYNC_ERROR_TRAILING = "Sync error - open for details";
// Re-render cadence while a job runs, so the estimate ages (and falls
// back to the plain count on a stall) even when no job event arrives.
const TICK_MS = 1_000;

// Trailing state priority: lifecycle ("Starting...") first, then any
// recorded error, then the quiet index percentage. Error and state text
// lives here; the popover the handle opens carries the same priority as
// its status line (see selectPopoverStatus).
export function selectHandleState(
  account: AccountStatus | null,
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): HandleState | null {
  if (account === null || account.source === null) return null;
  const label = accountLabel(account);
  if (mlx === null || (mlx.phase !== "ready" && mlx.phase !== "failed")) {
    return { label, trailing: "Starting..." };
  }
  if (mlx.phase === "failed") {
    return { label, trailing: "Model error - open for details" };
  }
  if (jobs?.jobs.some((job) => job.phase === "error")) {
    return { label, trailing: SYNC_ERROR_TRAILING };
  }
  if (store?.lastError !== null && store?.lastError !== undefined) {
    return { label, trailing: SYNC_ERROR_TRAILING };
  }
  if (store?.lastSyncError !== null && store?.lastSyncError !== undefined) {
    return { label, trailing: SYNC_ERROR_TRAILING };
  }
  const indexJob = jobs?.jobs.find((job) => job.id === "embedding_backfill");
  if (
    indexJob !== undefined &&
    (indexJob.phase === "running" || indexJob.phase === "fetching_model") &&
    indexJob.total > 0
  ) {
    const percentValue = percent(indexJob.processed, indexJob.total);
    return { label, trailing: `Index ${formatCount(percentValue)}%` };
  }
  return { label, trailing: null };
}

export type PopoverStatusKind =
  | "up-to-date"
  | "starting"
  | "model-error"
  | "sync-error"
  | "progress";

export type PopoverStatus = { kind: PopoverStatusKind; text: string };

// The popover's status line. Priority mirrors selectHandleState:
// lifecycle first, then any recorded error, then live progress with the
// honest ETA, then the plain all-good line.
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
  job: NonNullable<ReturnType<typeof selectActiveJob>>,
  samples: ProgressSample[],
  nowMs: number,
): string {
  const base = `${jobVerb(job.id)} ${formatCount(job.processed)} of ${formatCount(job.total)}`;
  const eta = estimateEta(samples, nowMs);
  if (eta.kind === "estimating") return `${base} — estimating…`;
  if (eta.kind === "stable") return `${base} — ${formatEta(eta.etaMs)}`;
  // Stalled: show the plain count rather than a frozen estimate.
  return base;
}

function accountLabel(account: AccountStatus): string {
  const source = account.source;
  if (source === null) return "";
  return `${source.label} - ${formatCount(account.messageCount)} messages`;
}

function SourceHandle() {
  const account = useStore($accountStatus);
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);
  const [open, setOpen] = useState(false);
  // Status inputs live in state, not refs: the estimate must only change
  // on job events and on the tick, never mid-render.
  const [snapshot, setSnapshot] = useState<{
    samples: ProgressSample[];
    nowMs: number;
  }>(() => ({ samples: [], nowMs: 0 }));
  const tracker = useRef<EtaTracker | null>(null);
  if (tracker.current === null) tracker.current = new EtaTracker();

  const activeJob = selectActiveJob(jobs);
  const hasActiveJob = activeJob !== null;

  useEffect(() => {
    const current = tracker.current;
    if (current === null) return;
    const observedAt = Date.now();
    current.observe(activeJob, observedAt);
    setSnapshot({ samples: current.samples(), nowMs: Date.now() });
  }, [activeJob]);

  useEffect(() => {
    if (!hasActiveJob) return;
    // Re-render once a second so the estimate ages (and falls back to
    // the plain count on a stall) even when no job event arrives.
    const interval = setInterval(() => {
      setSnapshot((previous) => ({ ...previous, nowMs: Date.now() }));
    }, TICK_MS);
    return () => {
      clearInterval(interval);
    };
  }, [hasActiveJob]);

  const state = selectHandleState(account, mlx, store, jobs);
  if (state === null) return null;

  const status = selectPopoverStatus(
    mlx,
    store,
    jobs,
    snapshot.samples,
    snapshot.nowMs,
  );

  return (
    <div className="source-handle">
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            className="source-handle-button"
            aria-haspopup="dialog"
          >
            <span className="source-handle-name">{state.label}</span>
            {state.trailing !== null && (
              <span className="source-handle-trailing">{state.trailing}</span>
            )}
          </button>
        </PopoverTrigger>
        <PopoverContent className="w-64" align="start" aria-label={state.label}>
          <div className="font-medium">{state.label}</div>
          <div className="text-muted-foreground text-xs" data-status={status.kind}>
            {status.text}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}

export default SourceHandle;
