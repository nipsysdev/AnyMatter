import "./SourceHandle.css";
import { useEffect, useRef, useState } from "react";
import { useStore } from "@nanostores/react";
import { $accountStatus, $importing } from "../account/store";
import { sourceIdentity } from "../account/identity";
import type { AccountStatus } from "../account/ipc";
import { $jobs, type JobsStatus } from "../jobs/store";
import {
  EtaTracker,
  estimateEta,
  formatEta,
  jobVerb,
  selectActiveJob,
  selectRunningJob,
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

export type HandleIndicator =
  | { kind: "spinner" }
  | { kind: "progress"; percent: number }
  | { kind: "error" };

export type HandleState = { label: string; indicator: HandleIndicator | null };

// Re-render cadence while a job runs, so the estimate ages (and falls
// back to the plain count on a stall) even when no job event arrives.
const TICK_MS = 1_000;

// The ambient label cycling beside the loader while the pipeline works.
// Deliberately not state-driven: the words are a heartbeat, not a phase
// readout — the precise state stays in the popover.
const AMBIENT_WORDS = ["Reading…", "Indexing…", "Preparing…"];
const AMBIENT_ROTATE_MS = 3_000;
const AMBIENT_FADE_MS = 200;

function prefersReducedMotion(): boolean {
  // jsdom and older webviews may not carry matchMedia at all.
  return typeof window.matchMedia === "function"
    ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
    : false;
}

function hasRecordedError(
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

// The header's one state: the owner's address stays the label, and the
// indicator carries everything else — an import spinner, a job loader,
// or the error dot whose details live in the popover. Import outranks
// everything; any recorded error outranks the other processing signals
// (the dot wins, processing indicators stop); any running job or a
// model that has not reached ready keeps a loader showing — the thin
// bar when the total is known, the spinner when it is not. The
// indicator being null means idle and healthy.
export function selectHandleState(
  account: AccountStatus | null,
  importing: boolean,
  mlx: MlxStatus | null,
  store: StoreStatus | null,
  jobs: JobsStatus | null,
): HandleState | null {
  if (account === null || account.source === null) return null;
  const identity = sourceIdentity(account);
  if (identity === null) return null;
  if (importing) return { label: identity, indicator: { kind: "spinner" } };
  if (hasRecordedError(mlx, store, jobs)) {
    return { label: identity, indicator: { kind: "error" } };
  }
  const runningJob = selectRunningJob(jobs);
  if (runningJob !== null) {
    return runningJob.total > 0
      ? {
          label: identity,
          indicator: {
            kind: "progress",
            percent: percent(runningJob.processed, runningJob.total),
          },
        }
      : { label: identity, indicator: { kind: "spinner" } };
  }
  if (isPipelineBusy(importing, mlx, store, jobs))
    return { label: identity, indicator: { kind: "spinner" } };
  return { label: identity, indicator: null };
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

// The address shows in exactly one place at a time. While any
// processing is ongoing — an import, a running job, a model starting —
// the header is indicator-only and the popover carries the address;
// when idle, or on a recorded error (the red dot accompanies the
// address), the header shows the address and the popover drops the
// identity line.
export function isProcessingIndicator(
  indicator: HandleIndicator | null,
): boolean {
  return indicator !== null && indicator.kind !== "error";
}

function Indicator({ indicator }: { readonly indicator: HandleIndicator }) {
  if (indicator.kind === "spinner") {
    return <span className="source-handle-spinner" aria-hidden="true" />;
  }
  if (indicator.kind === "progress") {
    return (
      <span className="source-handle-progress" aria-hidden="true">
        <span
          className="source-handle-progress-fill"
          style={{ width: `${String(indicator.percent)}%` }}
        />
      </span>
    );
  }
  return <span className="source-handle-error-dot" aria-hidden="true" />;
}

function SourceHandle() {
  const account = useStore($accountStatus);
  const importing = useStore($importing);
  const mlx = useStore($mlxStatus);
  const store = useStore($storeStatus);
  const jobs = useStore($jobs);
  const [open, setOpen] = useState(false);
  // One reduced-motion read at mount: the label either rotates with its
  // soft cross-fade or holds the first word, still.
  const [reducedMotion] = useState(prefersReducedMotion);
  const [wordIndex, setWordIndex] = useState(0);
  const [fading, setFading] = useState(false);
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

  const busy = isPipelineBusy(importing, mlx, store, jobs);

  // A single timer owns the rotation: the word index changes only here,
  // so the one-second estimate tick never disturbs the cycle. Each word
  // fades out before the swap and the next one fades back in.
  useEffect(() => {
    if (!busy || reducedMotion) return undefined;
    let swap: ReturnType<typeof setTimeout> | undefined;
    const interval = setInterval(() => {
      setFading(true);
      swap = setTimeout(() => {
        setWordIndex((previous) => (previous + 1) % AMBIENT_WORDS.length);
        setFading(false);
      }, AMBIENT_FADE_MS);
    }, AMBIENT_ROTATE_MS);
    return () => {
      clearInterval(interval);
      if (swap !== undefined) clearTimeout(swap);
      setFading(false);
      setWordIndex(0);
    };
  }, [busy, reducedMotion]);

  const state = selectHandleState(account, importing, mlx, store, jobs);
  if (state === null) return null;
  const processing = isProcessingIndicator(state.indicator);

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
            {!processing && (
              <span className="source-handle-name">{state.label}</span>
            )}
            {busy && (
              <span
                className={`source-handle-ambient${
                  fading ? " source-handle-ambient-fading" : ""
                }`}
              >
                {AMBIENT_WORDS[reducedMotion ? 0 : wordIndex]}
              </span>
            )}
            {state.indicator !== null && <Indicator indicator={state.indicator} />}
          </button>
        </PopoverTrigger>
        <PopoverContent className="w-64" align="start" aria-label={state.label}>
          {processing && (
            <div className="text-muted-foreground text-xs">{state.label}</div>
          )}
          <div className="text-muted-foreground text-xs" data-status={status.kind}>
            {status.text}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}

export default SourceHandle;
